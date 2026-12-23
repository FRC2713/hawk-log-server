//! DuckDB's native protocol runs in the same instance as the importer. Both
//! hooks run on transient connections, so session credentials live in Rust.
//! DuckDB verifies extension signatures and never downloads on startup.
use super::*;
use crate::auth::Auth;
use duckdb::{
    arrow::{
        array::{Array, BooleanArray, RecordBatch, StringArray},
        datatypes::DataType,
    },
    vscalar::{ArrowFunctionSignature, VArrowScalar},
};
use std::{collections::HashMap, net::Ipv4Addr, sync::Mutex};

/// The authorization hook keeps one credential digest per Quack session.
pub const MAX_QUACK_CONNECTIONS: u16 = 1024;

pub struct QuackOptions {
    pub port: u16,
    pub team: Option<Ipv4Addr>,
    pub max_connections: u16,
    pub extensions: Option<PathBuf>,
    pub auth: Auth,
}

/// Keep a control connection until the HTTP listener has shut down.
pub struct Quack {
    control: Reader,
    uris: Vec<String>,
}

impl Drop for Quack {
    fn drop(&mut self) {
        for uri in &self.uris {
            if let Err(e) = self
                .control
                .conn
                .execute_batch(&format!("CALL quack_stop('{uri}')"))
            {
                eprintln!("Could not stop Quack cleanly. {e}");
            }
        }
    }
}

impl Store {
    pub fn open_with_quack(
        root: &Path,
        database: DatabaseOptions,
        options: QuackOptions,
    ) -> Result<(Store, Quack)> {
        if options.port == 0 {
            return Err(Error::new(
                "invalid_arguments",
                "Choose a nonzero Quack port.",
            ));
        }
        if !(1..=MAX_QUACK_CONNECTIONS).contains(&options.max_connections) {
            return Err(Error::new(
                "invalid_arguments",
                format!("Choose 1–{MAX_QUACK_CONNECTIONS} Quack connections."),
            ));
        }
        let (port, team) = (options.port, options.team);
        let db = Store::initialize(root, database, Some(options))?;
        let mut server = Quack {
            control: db.reader()?,
            uris: Vec::new(),
        };
        // Both listeners use the same authentication hooks. Keep the localhost
        // restriction unless an explicit team address passed the Suite checks.
        // Caddy terminates TLS. Remote HTTP travels inside WireGuard.
        for ip in std::iter::once(Ipv4Addr::LOCALHOST).chain(team) {
            let uri = format!("quack:{ip}:{port}");
            let nonce = uuid::Uuid::new_v4().simple();
            let allow_other = ip != Ipv4Addr::LOCALHOST;
            server.control.conn.execute_batch(&format!(
                "CALL quack_serve('{uri}', token='{nonce}', allow_other_hostname={allow_other}, disable_ssl=true)"
            ))?;
            server.uris.push(uri);
        }
        Ok((db, server))
    }
}

pub(super) fn configure(conn: &Connection, options: QuackOptions) -> Result<()> {
    // Quack needs httpfs's crypto provider even when serving over loopback.
    for ext in ["httpfs", "quack"] {
        let location = match &options.extensions {
            Some(dir) => path_sql(&dir.join(format!("{ext}.duckdb_extension"))),
            None => ext.to_owned(),
        };
        conn.execute_batch(&format!("LOAD {location}")).map_err(|e| {
            Error::new(
                "missing_extension",
                format!("Could not load {ext}. Install the signed DuckDB 2.0.0 extensions before enabling Quack. {e}"),
            )
        })?;
    }
    let policy = Arc::new(Policy {
        auth: options.auth,
        sessions: Mutex::default(),
    });
    conn.register_scalar_function_with_state::<Hook>("hawk_quack_check", &Some(policy))?;
    conn.execute_batch(&format!(
        "
        SET GLOBAL quack_authentication_function='hawk_quack_check';
        SET GLOBAL quack_authorization_function='hawk_quack_check';
        SET GLOBAL quack_server_max_connections={};
        SET GLOBAL quack_server_stream_buffer_bytes=16777216;
        SET GLOBAL quack_target_batch_bytes=4194304;
    ",
        options.max_connections
    ))?;
    Ok(())
}

struct Policy {
    auth: Auth,
    // No disconnect hook is available. Bound retained digests and evict the
    // least recently used session when full. An evicted client reconnects.
    sessions: Mutex<HashMap<String, (String, std::time::Instant)>>,
}

impl Policy {
    fn authenticate(&self, sid: &str, token: &str) -> bool {
        let hash = crate::core::access::hash(token);
        if !self.auth.accepts_hash(&hash) {
            return false;
        }
        let Ok(mut sessions) = self.sessions.lock() else {
            return false;
        };
        if sessions.len() >= usize::from(MAX_QUACK_CONNECTIONS)
            && let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, (_, t))| *t)
                .map(|(id, _)| id.clone())
        {
            sessions.remove(&oldest);
        }
        sessions.insert(sid.to_owned(), (hash, std::time::Instant::now()));
        true
    }

    fn authorize(&self, sid: &str, sql: &str) -> bool {
        let hash = {
            let Ok(mut sessions) = self.sessions.lock() else {
                return false;
            };
            let Some((hash, last)) = sessions.get_mut(sid) else {
                return false;
            };
            *last = std::time::Instant::now();
            hash.clone()
        };
        self.auth.accepts_hash(&hash) && allowed(sql)
    }
}

fn allowed(sql: &str) -> bool {
    // ATTACH uses transactions and catalog discovery. All other statements
    // must pass the same single SELECT syntax checks as the browser.
    matches!(sql.trim(), "BEGIN TRANSACTION" | "COMMIT" | "ROLLBACK")
        || (sql.len() <= 16 * 1024
            && query::validate_functions(
                sql,
                "duckdb_schemas duckdb_tables duckdb_views current_database",
            )
            .is_ok())
}

// Quack calls the three-argument overload on connect, the two-argument
// overload on prepare. Neither function is available to user SQL.
struct Hook;
impl VArrowScalar for Hook {
    type State = Option<Arc<Policy>>;
    fn signatures() -> Vec<ArrowFunctionSignature> {
        [2, 3]
            .into_iter()
            .map(|n| ArrowFunctionSignature::exact(vec![DataType::Utf8; n], DataType::Boolean))
            .collect()
    }
    fn invoke(
        state: &Self::State,
        input: RecordBatch,
    ) -> std::result::Result<Arc<dyn Array>, Box<dyn std::error::Error>> {
        let policy = state.as_ref().ok_or("Missing Quack access policy")?;
        let strings = |i| {
            input
                .column(i)
                .as_any()
                .downcast_ref::<StringArray>()
                .ok_or("Invalid Quack parameters")
        };
        let mut results = Vec::with_capacity(input.num_rows());
        for pair in strings(0)?.iter().zip(strings(1)?.iter()) {
            results.push(match pair {
                (Some(sid), Some(secret)) if input.num_columns() == 3 => {
                    policy.authenticate(sid, secret)
                }
                (Some(sid), Some(sql)) => policy.authorize(sid, sql),
                _ => false,
            });
        }
        Ok(Arc::new(BooleanArray::from(results)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_extensions_leave_a_usable_offline_store() {
        let root = tempfile::tempdir().unwrap();
        let result = Store::open_with_quack(
            root.path(),
            DatabaseOptions::default(),
            QuackOptions {
                port: 9494,
                team: None,
                max_connections: 16,
                extensions: Some(root.path().join("missing")),
                auth: Auth::local(root.path(), "local-test-token").unwrap(),
            },
        );
        assert_eq!(result.err().unwrap().code, "missing_extension");
        let offline = Store::open(root.path()).unwrap();
        assert!(offline.entries().unwrap().is_empty());
    }

    #[test]
    fn quack_allows_reads_and_rechecks_each_credential() {
        let root = tempfile::tempdir().unwrap();
        let lib = crate::core::access::AccessStore::open(root.path()).unwrap();
        let token = lib.create_token("analyst", None).unwrap();
        let policy = Policy {
            auth: Auth::open(root.path(), None, None, None, None).unwrap(),
            sessions: Mutex::default(),
        };
        assert!(!policy.authenticate("a", "wrong"));
        assert!(!policy.authorize("a", "SELECT 1"));
        assert!(policy.authenticate("a", &token.secret));
        assert!(policy.authorize("a", "SELECT count(*) FROM records"));
        assert!(policy.authorize("a", "SELECT * FROM duckdb_schemas()"));
        for sql in [
            "COMMIT; DELETE FROM sessions",
            "SELECT 1; DROP TABLE fields",
            "SELECT * FROM read_csv('x')",
            "SELECT * FROM quack_query('x','SELECT 1')",
            "SELECT hawk_quack_check('id','x','x')",
            "SET enable_external_access=true",
        ] {
            assert!(!policy.authorize("a", sql), "{sql}");
        }
        lib.revoke_token(&token.token.id, None).unwrap();
        assert!(!policy.authorize("a", "SELECT 1"));
    }
}
