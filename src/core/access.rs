//! Who may use a shared library over HTTP: personal tokens, and OAuth clients with
//! the access and refresh tokens issued to them.
//!
//! Access lives in `access.sqlite` beside the catalog, not in DuckLake: tokens are
//! refreshed every hour and must not wait behind an import or appear as snapshots.
//! Only SHA-256 hashes of secrets are stored. The file never syncs to copies.
use super::*;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

const FILE: &str = "access.sqlite";
/// Secrets accepted as bearer tokens.
const BEARER_PREFIX: &str = "hst_";
/// Refresh tokens, which only the token endpoint accepts.
const REFRESH_PREFIX: &str = "hsr_";
const CLIENT_SECRET_PREFIX: &str = "hsc_";
pub const ACCESS_TTL_MS: i64 = 60 * 60 * 1000;
const REFRESH_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tokens (
  id TEXT PRIMARY KEY, kind TEXT NOT NULL, name TEXT NOT NULL, subject TEXT,
  client_id TEXT, token_hash TEXT NOT NULL UNIQUE, created_ms INTEGER NOT NULL,
  expires_ms INTEGER, revoked_ms INTEGER);
CREATE TABLE IF NOT EXISTS clients (
  id TEXT PRIMARY KEY, name TEXT NOT NULL, redirect_uris TEXT NOT NULL,
  secret_hash TEXT, created_ms INTEGER NOT NULL);";

#[derive(Debug, Clone, Serialize)]
pub struct Token {
    pub id: String,
    pub name: String,
    /// The signed-in person who created it, when created through the server.
    pub subject: Option<String>,
    pub created_ms: i64,
    pub revoked_ms: Option<i64>,
}
/// A new token. The secret is shown once and never stored.
#[derive(Debug, Clone, Serialize)]
pub struct IssuedToken {
    #[serde(flatten)]
    pub token: Token,
    pub secret: String,
}

/// A verified bearer token.
#[derive(Debug, Clone)]
pub struct Bearer {
    pub token_id: String,
    pub subject: Option<String>,
    /// An OAuth grant has narrower permissions than a personal token.
    pub oauth: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Client {
    pub id: String,
    pub name: String,
    pub redirect_uris: Vec<String>,
    /// Confidential clients authenticate at the token endpoint with a secret.
    pub confidential: bool,
}

/// Tokens returned by the OAuth token endpoint.
#[derive(Debug, Clone)]
pub struct Grant {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in_seconds: i64,
}

pub(crate) fn hash(secret: &str) -> String {
    format!("{:x}", Sha256::digest(secret.as_bytes()))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn secret(prefix: &str) -> String {
    format!("{prefix}{}{}", id(), id())
}

fn checked_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(Error::new(
            "invalid_arguments",
            "Name must be 1–100 characters",
        ));
    }
    Ok(name.into())
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Error::new("database", error)
    }
}

impl Library {
    fn access(&self) -> Result<Connection> {
        let conn = Connection::open(self.root.join(FILE))?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(SCHEMA)?;
        Ok(conn)
    }

    /// A personal token for scripts, the plugin and copies. `subject` is the
    /// signed-in person when created through the server's token page.
    pub fn create_token(&self, name: &str, subject: Option<&str>) -> Result<IssuedToken> {
        let secret = secret(BEARER_PREFIX);
        let token = Token {
            id: id(),
            name: checked_name(name)?,
            subject: subject.map(str::to_owned),
            created_ms: now_ms(),
            revoked_ms: None,
        };
        self.access()?.execute(
            "INSERT INTO tokens (id,kind,name,subject,token_hash,created_ms) VALUES (?,'personal',?,?,?,?)",
            params![token.id, token.name, token.subject, hash(&secret), token.created_ms],
        )?;
        Ok(IssuedToken { token, secret })
    }

    /// Personal tokens, all of them or only those `subject` created.
    pub fn tokens(&self, subject: Option<&str>) -> Result<Vec<Token>> {
        let conn = self.access()?;
        let mut statement = conn.prepare(
            "SELECT id,name,subject,created_ms,revoked_ms FROM tokens
             WHERE kind='personal' AND (?1 IS NULL OR subject=?1) ORDER BY created_ms,id",
        )?;
        Ok(statement
            .query_map([subject], |r| {
                Ok(Token {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    subject: r.get(2)?,
                    created_ms: r.get(3)?,
                    revoked_ms: r.get(4)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?)
    }

    /// Revoke a personal token; with `subject`, only one that person created.
    pub fn revoke_token(&self, token: &str, subject: Option<&str>) -> Result<()> {
        let changed = self.access()?.execute(
            "UPDATE tokens SET revoked_ms=?1 WHERE id=?2 AND kind='personal'
             AND revoked_ms IS NULL AND (?3 IS NULL OR subject=?3)",
            params![now_ms(), token, subject],
        )?;
        if changed != 1 {
            return Err(Error::new(
                "missing_entity",
                "No active token has this ID; list tokens to find it",
            ));
        }
        Ok(())
    }

    /// The active personal or OAuth access token with this secret, if any.
    pub fn verify_token(&self, secret: &str) -> Result<Option<Bearer>> {
        if !secret.starts_with(BEARER_PREFIX) {
            return Ok(None);
        }
        self.verify_token_hash(&hash(secret))
    }

    /// For server sessions that keep only the digest after authentication.
    pub(crate) fn verify_token_hash(&self, digest: &str) -> Result<Option<Bearer>> {
        // Quack rechecks each query. A read should neither create a token
        // database on a local laptop nor run schema setup during a write.
        let path = self.root.join(FILE);
        if !path.try_exists()? {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(conn
            .query_row(
                "SELECT id,subject,kind='access' FROM tokens WHERE token_hash=? AND kind IN ('personal','access')
                 AND revoked_ms IS NULL AND (expires_ms IS NULL OR expires_ms>?)",
                params![digest, now_ms()],
                |r| {
                    Ok(Bearer {
                        token_id: r.get(0)?,
                        subject: r.get(1)?,
                        oauth: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    /// Register an OAuth client (RFC 7591). A confidential client gets a secret.
    pub fn register_client(
        &self,
        name: &str,
        redirect_uris: Vec<String>,
        confidential: bool,
    ) -> Result<(Client, Option<String>)> {
        if redirect_uris.is_empty()
            || redirect_uris.len() > 10
            || !redirect_uris.iter().all(|uri| valid_redirect(uri))
        {
            return Err(Error::new(
                "invalid_redirect_uri",
                "Redirect addresses must use https, or http on this computer",
            ));
        }
        let client = Client {
            id: id(),
            name: checked_name(name)?,
            redirect_uris,
            confidential,
        };
        let secret = confidential.then(|| secret(CLIENT_SECRET_PREFIX));
        self.access()?.execute(
            "INSERT INTO clients VALUES (?,?,?,?,?)",
            params![
                client.id,
                client.name,
                serde_json::to_string(&client.redirect_uris)
                    .map_err(|e| Error::new("serialization", e))?,
                secret.as_deref().map(hash),
                now_ms()
            ],
        )?;
        Ok((client, secret))
    }

    pub fn client(&self, id: &str) -> Result<Option<Client>> {
        let row = self
            .access()?
            .query_row(
                "SELECT name,redirect_uris,secret_hash IS NOT NULL FROM clients WHERE id=?",
                [id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?)),
            )
            .optional()?;
        row.map(|(name, uris, confidential)| {
            Ok(Client {
                id: id.into(),
                name,
                redirect_uris: serde_json::from_str(&uris)
                    .map_err(|e| Error::new("invalid_catalog", e))?,
                confidential,
            })
        })
        .transpose()
    }

    /// Whether `secret` belongs to this confidential client.
    pub fn verify_client_secret(&self, client: &str, secret: &str) -> Result<bool> {
        Ok(self
            .access()?
            .query_row(
                "SELECT 1 FROM clients WHERE id=? AND secret_hash=?",
                params![client, hash(secret)],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Issue an access and refresh token to a client for a signed-in person.
    pub fn issue_grant(&self, client: &str, subject: &str) -> Result<Grant> {
        let mut conn = self.access()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let grant = insert_grant(&tx, client, subject)?;
        tx.commit()?;
        Ok(grant)
    }

    /// Exchange a refresh token for new tokens; the old refresh token stops working.
    /// Reusing a spent refresh token revokes every token of that client and person,
    /// since one of the two holders is not who they claim.
    pub fn refresh_grant(&self, client: &str, refresh: &str) -> Result<Option<Grant>> {
        if !refresh.starts_with(REFRESH_PREFIX) {
            return Ok(None);
        }
        let mut conn = self.access()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_ms();
        let found: Option<(String, String, Option<i64>, i64)> = tx
            .query_row(
                "SELECT id,subject,revoked_ms,expires_ms FROM tokens
                 WHERE token_hash=? AND kind='refresh' AND client_id=?",
                params![hash(refresh), client],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((token, subject, revoked, expires)) = found else {
            return Ok(None);
        };
        if revoked.is_some() {
            tx.execute(
                "UPDATE tokens SET revoked_ms=? WHERE client_id=? AND subject=? AND revoked_ms IS NULL",
                params![now, client, subject],
            )?;
            tx.commit()?;
            return Ok(None);
        }
        if expires <= now {
            return Ok(None);
        }
        tx.execute(
            "UPDATE tokens SET revoked_ms=? WHERE id=?",
            params![now, token],
        )?;
        let grant = insert_grant(&tx, client, &subject)?;
        tx.commit()?;
        Ok(Some(grant))
    }
}

fn insert_grant(conn: &Connection, client: &str, subject: &str) -> Result<Grant> {
    let now = now_ms();
    let grant = Grant {
        access_token: secret(BEARER_PREFIX),
        refresh_token: secret(REFRESH_PREFIX),
        expires_in_seconds: ACCESS_TTL_MS / 1000,
    };
    for (kind, secret, ttl) in [
        ("access", &grant.access_token, ACCESS_TTL_MS),
        ("refresh", &grant.refresh_token, REFRESH_TTL_MS),
    ] {
        conn.execute(
            "INSERT INTO tokens (id,kind,name,subject,client_id,token_hash,created_ms,expires_ms)
             SELECT ?,?,name,?,id,?,?,? FROM clients WHERE id=?",
            params![id(), kind, subject, hash(secret), now, now + ttl, client],
        )?;
    }
    Ok(grant)
}

/// https anywhere, or http only to this computer (desktop and CLI clients).
fn valid_redirect(uri: &str) -> bool {
    if uri.len() > 2000 || uri.contains(['#', '\\']) {
        return false;
    }
    let Ok(uri) = uri.parse::<ureq::http::Uri>() else {
        return false;
    };
    let Some(authority) = uri.authority() else {
        return false;
    };
    let host = authority.host();
    if host.is_empty() || authority.as_str().contains('@') {
        return false;
    }
    if authority.as_str() != host && authority.port_u16().is_none() {
        return false;
    }
    match uri.scheme_str() {
        Some("https") => true,
        Some("http") => matches!(host, "localhost" | "127.0.0.1" | "[::1]"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::valid_redirect;

    #[test]
    fn redirects_need_https_or_this_computer() {
        assert!(valid_redirect("https://claude.ai/api/mcp/auth_callback"));
        assert!(valid_redirect("http://localhost:6274/oauth/callback"));
        assert!(valid_redirect("http://127.0.0.1/cb"));
        assert!(valid_redirect("http://[::1]:3000/cb"));
        assert!(!valid_redirect("http://example.com/cb"));
        assert!(!valid_redirect("http://localhost:123@example.com/cb"));
        assert!(!valid_redirect("https://example.com:abc/cb"));
        assert!(!valid_redirect("http://localhost.example.com/cb"));
        assert!(!valid_redirect("https://claude.ai/cb#fragment"));
        assert!(!valid_redirect("javascript:alert(1)"));
    }
}
