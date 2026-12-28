use super::{Auth, SuiteSignIn};
use crate::core::{Error, Result, access::AccessStore};
use clap::{Args, Subcommand};
use std::path::{Path, PathBuf};

#[derive(Args, Default)]
#[group(id = "sign_in")]
pub struct Options {
    /// Allow direct local browser use alongside personal or API tokens. Never use behind a proxy.
    #[arg(long, conflicts_with = "public_url")]
    local: bool,
    /// Public HTTPS origin for browser sign-in and MCP authorization.
    #[arg(long, env = "HAWK_LOG_PUBLIC_URL", requires = "suite_issuer")]
    public_url: Option<String>,
    /// Issuer of the suite gateway's signed session.
    #[arg(long, env = "HAWK_LOG_SUITE_ISSUER", requires_all = ["public_url", "suite_team", "suite_public_key"])]
    suite_issuer: Option<String>,
    /// Slack workspace ID allowed to sign in.
    #[arg(long, env = "HAWK_LOG_SUITE_TEAM", requires = "suite_issuer")]
    suite_team: Option<String>,
    /// RSA public key of the suite gateway (PEM).
    #[arg(long, env = "HAWK_LOG_SUITE_PUBLIC_KEY", requires = "suite_issuer")]
    suite_public_key: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Manage team credentials without starting the server.
    #[command(subcommand)]
    Token(TokenCommand),
}

#[derive(Subcommand)]
enum TokenCommand {
    /// Create a personal token and display its secret once.
    Create {
        #[arg(long)]
        name: String,
    },
    /// List personal tokens without revealing their secrets.
    List,
    /// Stop accepting a token.
    Revoke {
        #[arg(long)]
        id: String,
    },
}

impl Options {
    // The address goes into HTML and copyable SQL. Never derive it from Host.
    pub fn quack_uri(&self, port: Option<u16>) -> Result<String> {
        let Some(port) = port else {
            return Ok(String::new());
        };
        let Some(url) = &self.public_url else {
            return Ok(format!("quack:127.0.0.1:{port}"));
        };
        let invalid = || {
            Error::new(
                "invalid_arguments",
                "Use a public HTTPS hostname and a valid port for Quack.",
            )
        };
        let address = url
            .trim()
            .trim_end_matches('/')
            .strip_prefix("https://")
            .ok_or_else(invalid)?;
        let (host, port) = address.split_once(':').unwrap_or((address, "443"));
        let port = port.parse::<u16>().map_err(|_| invalid())?;
        if port == 0
            || host.is_empty()
            || !host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.'))
        {
            return Err(invalid());
        }
        Ok(format!("quack:{host}:{port}"))
    }

    pub fn has_suite_config(&self) -> bool {
        self.public_url.is_some() && !self.local
    }

    pub fn handle_command(&self, root: &Path) -> Result<bool> {
        let Some(Command::Token(command)) = &self.command else {
            return Ok(false);
        };
        let library = AccessStore::open(root)?;
        let reply = match command {
            TokenCommand::Create { name } => {
                serde_json::to_string(&library.create_token(name, None)?)
            }
            TokenCommand::List => serde_json::to_string(&library.tokens(None)?),
            TokenCommand::Revoke { id } => {
                library.revoke_token(id, None)?;
                serde_json::to_string(&serde_json::json!({"revoked": id}))
            }
        };
        println!("{}", reply.map_err(|e| Error::new("serialization", e))?);
        Ok(true)
    }

    pub fn open(&self, root: &Path, port: u16) -> Result<Auth> {
        let token = std::env::var("HAWK_LOG_TOKEN").ok();
        self.open_with_token(root, port, token.as_deref())
    }

    fn open_with_token(&self, root: &Path, port: u16, token: Option<&str>) -> Result<Auth> {
        let suite = match (&self.suite_issuer, &self.suite_team, &self.suite_public_key) {
            (Some(issuer), Some(team_id), Some(path)) => Some(SuiteSignIn {
                issuer: issuer.clone(),
                team_id: team_id.clone(),
                public_key_pem: std::fs::read_to_string(path)?,
            }),
            (None, None, None) => None,
            _ => {
                return Err(Error::new(
                    "invalid_arguments",
                    "Supply the suite issuer, team and public key together.",
                ));
            }
        };
        // Keep existing token-protected installations protected, even after
        // their last personal credential was revoked.
        let local = self.local
            || (suite.is_none()
                && token.is_none()
                && AccessStore::open(root)?.tokens(None)?.is_empty());
        Auth::open(
            root,
            token,
            self.public_url.as_deref(),
            suite,
            local.then_some(port),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        body::Body,
        http::{Request, StatusCode},
        routing::post,
    };
    use jsonwebtoken::{Algorithm, EncodingKey, Header};
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use tower::ServiceExt;

    const PUBLIC: &str = "https://logs.test";
    const ISSUER: &str = "https://apps.suite.test/";
    const TEAM: &str = "TTEST";

    #[test]
    fn quack_address_uses_the_configured_origin_or_local_listener() {
        let mut options = Options::default();
        assert_eq!(options.quack_uri(None).unwrap(), "");
        assert_eq!(
            options.quack_uri(Some(1234)).unwrap(),
            "quack:127.0.0.1:1234"
        );
        options.public_url = Some(PUBLIC.into());
        assert_eq!(
            options.quack_uri(Some(9494)).unwrap(),
            "quack:logs.test:443"
        );
        options.public_url = Some("https://logs.test:8443/".into());
        assert_eq!(
            options.quack_uri(Some(9494)).unwrap(),
            "quack:logs.test:8443"
        );
        for bad in [
            "https://logs.test:99999",
            "https://a'b.test",
            "https://a&b.test",
        ] {
            options.public_url = Some(bad.into());
            assert!(options.quack_uri(Some(9494)).is_err());
        }
    }

    #[test]
    fn server_cli_accepts_personal_token_commands_before_the_database_exists() {
        use clap::Parser;
        let dir = tempfile::tempdir().unwrap();
        let parse = |args: &[&str]| {
            crate::Options::try_parse_from(
                ["hawk-log-server", "--data", dir.path().to_str().unwrap()]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
            .unwrap()
        };
        let create = parse(&["token", "create", "--name", "Laptop"]);
        assert!(create.auth.handle_command(&create.data).unwrap());
        let store = AccessStore::open(dir.path()).unwrap();
        let token = store.tokens(None).unwrap().pop().unwrap();
        assert_eq!(token.name, "Laptop");
        let list = parse(&["token", "list"]);
        assert!(list.auth.handle_command(&list.data).unwrap());
        let revoke = parse(&["token", "revoke", "--id", &token.id]);
        assert!(revoke.auth.handle_command(&revoke.data).unwrap());
        assert!(store.tokens(None).unwrap()[0].revoked_ms.is_some());
        assert!(!dir.path().join("logs.duckdb").exists());
    }

    fn protected(auth: &Auth) -> Router {
        auth.protect(
            Router::new()
                .route("/api/query", post(|| async {}))
                .route("/api/future/action", post(|| async {}))
                .route("/api-other/action", post(|| async {}))
                .route("/api/reprocess", post(|| async {}))
                .route("/api/move-logs", post(|| async {}))
                .route("/api/build-query", post(|| async {}))
                .route("/manifest", post(|| async {}))
                .route("/receive", post(|| async {}))
                .route("/align", post(|| async {}))
                .route("/mcp", post(|| async {}))
                .route("/api/logs", post(|| async {})),
        )
    }

    async fn bearer(router: &Router, path: &str, token: &str) -> StatusCode {
        let request = Request::post(path)
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        router.clone().oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn local_access_only_for_direct_browser_requests_to_the_listener() {
        use axum::extract::ConnectInfo;
        let dir = tempfile::tempdir().unwrap();
        let auth = Options::default()
            .open_with_token(dir.path(), 8787, None)
            .unwrap();
        assert!(auth.has_local_browser());
        assert!(!auth.accepts_hash("no token"));
        let router = protected(&auth);
        let request = |path, host: &str, origin: &str| {
            Request::post(path)
                .extension(ConnectInfo(
                    "127.0.0.1:4411".parse::<std::net::SocketAddr>().unwrap(),
                ))
                .header("host", host)
                .header("origin", origin)
                .header("x-hawk-log-server", "browser")
                .body(Body::empty())
                .unwrap()
        };
        let send = |req: Request<Body>| {
            let router = router.clone();
            async move { router.oneshot(req).await.unwrap().status() }
        };
        let direct = || request("/api/query", "127.0.0.1:8787", "http://127.0.0.1:8787");
        assert_eq!(send(direct()).await, StatusCode::OK);
        assert_eq!(
            send(request(
                "/api/reprocess",
                "127.0.0.1:8787",
                "http://127.0.0.1:8787"
            ))
            .await,
            StatusCode::OK
        );
        assert_eq!(
            send(request(
                "/api/build-query",
                "localhost:8787",
                "http://localhost:8787"
            ))
            .await,
            StatusCode::OK
        );
        assert_eq!(
            send(request(
                "/api/logs",
                "localhost:8787",
                "http://localhost:8787"
            ))
            .await,
            StatusCode::OK
        );
        for (path, host, origin) in [
            ("/mcp", "127.0.0.1:8787", "http://127.0.0.1:8787"),
            (
                "/api/build-query",
                "localhost:8787",
                "http://other.test:8787",
            ),
            ("/api/query", "localhost:8787", "http://localhost:9999"),
            ("/api/query", "localhost:9999", "http://localhost:9999"),
            ("/api/query", "other.test:8787", "http://other.test:8787"),
            ("/api/query", "127.0.0.1:8787", "null"),
        ] {
            assert_eq!(
                send(request(path, host, origin)).await,
                StatusCode::UNAUTHORIZED
            );
        }
        for (key, value) in [
            ("authorization", "Bearer bad"),
            ("x-forwarded-for", "127.0.0.1"),
            ("forwarded", "for=127.0.0.1"),
            ("sec-fetch-site", "cross-site"),
        ] {
            let mut req = direct();
            req.headers_mut().insert(key, value.parse().unwrap());
            assert_eq!(send(req).await, StatusCode::UNAUTHORIZED);
        }
        for header in ["origin", "host", "x-hawk-log-server"] {
            let mut req = direct();
            req.headers_mut().remove(header);
            assert_eq!(send(req).await, StatusCode::UNAUTHORIZED);
        }
        let mut remote = direct();
        remote.extensions_mut().insert(ConnectInfo(
            "192.0.2.1:1234".parse::<std::net::SocketAddr>().unwrap(),
        ));
        assert_eq!(send(remote).await, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn local_access_does_not_downgrade_configured_authentication() {
        let dir = tempfile::tempdir().unwrap();
        let options = Options::default();
        let browser = |options: &Options, token: Option<&str>| {
            options
                .open_with_token(dir.path(), 8787, token)
                .unwrap()
                .has_local_browser()
        };
        let shared = Some("standalone-test-token");
        assert!(!browser(&options, shared));
        let library = AccessStore::open(dir.path()).unwrap();
        let token = library.create_token("Laptop", None).unwrap();
        assert!(!browser(&options, None));
        let local = Options {
            local: true,
            ..Default::default()
        };
        assert!(browser(&local, shared));
        assert!(browser(&local, None));
        library.revoke_token(&token.token.id, None).unwrap();
        assert!(options.open_with_token(dir.path(), 8787, None).is_err());
        assert!(Auth::open(dir.path(), None, Some(PUBLIC), Some(suite()), Some(8787)).is_err());
    }

    #[tokio::test]
    async fn personal_tokens_are_revoked_on_both_interfaces_without_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = AccessStore::open(dir.path()).unwrap();
        assert!(Auth::open(dir.path(), None, None, None, None).is_err());
        let laptop = store.create_token("Laptop", Some("Ada")).unwrap();
        let phone = store.create_token("Phone", Some("Ben")).unwrap();
        let auth = Auth::open(dir.path(), None, None, None, None).unwrap();
        let router = protected(&auth);
        let digest = format!("{:x}", Sha256::digest(laptop.secret.as_bytes()));
        assert!(auth.accepts_hash(&digest));
        assert_eq!(
            bearer(&router, "/api/query", &laptop.secret).await,
            StatusCode::OK
        );
        assert_eq!(
            bearer(&router, "/api/query", &digest).await,
            StatusCode::UNAUTHORIZED
        );
        assert!(store.revoke_token(&laptop.token.id, Some("Ben")).is_err());
        store.revoke_token(&laptop.token.id, Some("Ada")).unwrap();
        assert!(!auth.accepts_hash(&digest));
        assert_eq!(
            bearer(&router, "/api/query", &laptop.secret).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            bearer(&router, "/api/logs", &phone.secret).await,
            StatusCode::OK
        );
        assert!(!dir.path().join("catalog.sqlite").exists());
        assert!(dir.path().join("access.sqlite").is_file());
    }

    fn suite() -> SuiteSignIn {
        SuiteSignIn {
            issuer: ISSUER.into(),
            team_id: TEAM.into(),
            public_key_pem: include_str!("../../tests/fixtures/suite/public-key.pem").into(),
        }
    }

    #[tokio::test]
    async fn oauth_grants_are_limited_to_mcp_and_quack_and_replay_revokes_them() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::open(dir.path(), None, Some(PUBLIC), Some(suite()), None).unwrap();
        let router = protected(&auth);
        let store = AccessStore::open(dir.path()).unwrap();
        let (client, _) = store
            .register_client("MCP", vec!["https://client.test/cb".into()], false)
            .unwrap();
        let grant = store.issue_grant(&client.id, "slack:TTEST:UADA").unwrap();
        let digest = format!("{:x}", Sha256::digest(grant.access_token.as_bytes()));
        assert!(auth.accepts_hash(&digest));
        assert_eq!(
            bearer(&router, "/mcp", &grant.access_token).await,
            StatusCode::OK
        );
        for path in [
            "/api/logs",
            "/api/query",
            "/api/reprocess",
            "/manifest",
            "/receive",
            "/align",
        ] {
            assert_eq!(
                bearer(&router, path, &grant.access_token).await,
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
        assert!(
            store
                .refresh_grant(&client.id, &grant.refresh_token)
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .refresh_grant(&client.id, &grant.refresh_token)
                .unwrap()
                .is_none()
        );
        assert!(!auth.accepts_hash(&digest));
        assert_eq!(
            bearer(&router, "/mcp", &grant.access_token).await,
            StatusCode::UNAUTHORIZED
        );
    }

    fn suite_cookie() -> String {
        let jwt = jsonwebtoken::encode(
            &Header::new(Algorithm::RS512),
            &json!({
                "sub": "slack:TTEST:UADA", "slack_team_id": TEAM, "slack_user_id": "UADA",
                "iss": ISSUER, "aud": "hawk-suite", "roles": ["suite/member"],
                "exp": jsonwebtoken::get_current_timestamp() + 3600,
            }),
            &EncodingKey::from_rsa_pem(include_bytes!(
                "../../tests/fixtures/suite/signing-key.pem"
            ))
            .unwrap(),
        )
        .unwrap();
        format!("AUTHP_ACCESS_TOKEN={jwt}")
    }

    #[tokio::test]
    async fn token_page_issues_once_and_revokes_only_the_members_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::open(dir.path(), None, Some(PUBLIC), Some(suite()), None).unwrap();
        let router = protected(&auth);
        let other = AccessStore::open(dir.path())
            .unwrap()
            .create_token("Private", Some("Ben"))
            .unwrap();
        let send = |form: Option<String>| {
            let router = router.clone();
            async move {
                let req = match form {
                    Some(data) => Request::post("/tokens")
                        .header("content-type", "application/x-www-form-urlencoded")
                        .header("cookie", suite_cookie())
                        .body(Body::from(data)),
                    None => Request::get("/tokens")
                        .header("cookie", suite_cookie())
                        .body(Body::empty()),
                }
                .unwrap();
                let response = router.oneshot(req).await.unwrap();
                assert_eq!(response.headers()["cache-control"], "no-store");
                let status = response.status();
                let body = axum::body::to_bytes(response.into_body(), 65536)
                    .await
                    .unwrap();
                (status, String::from_utf8(body.to_vec()).unwrap())
            }
        };
        let (status, list) = send(None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(list.contains("Personal tokens") && !list.contains("Private"));
        let key = list
            .split_once(r#"name="form" value=""#)
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        assert_eq!(
            send(Some("form=bad&action=create&name=Test".into()))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let (status, created) = send(Some(format!(
            "form={key}&action=create&name=Event%20%3Cone%3E"
        )))
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(created.contains("Event &lt;one&gt;"));
        let secret = created
            .split_once("<code>")
            .unwrap()
            .1
            .split_once("</code>")
            .unwrap()
            .0;
        assert_eq!(bearer(&router, "/api/query", secret).await, StatusCode::OK);
        let (_, current) = send(None).await;
        assert!(!current.contains(secret));
        let id = current
            .split_once("data-revoke=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        let (_, denied) = send(Some(format!(
            "form={key}&action=revoke&id={}",
            other.token.id
        )))
        .await;
        assert!(!denied.contains("Token revoked."));
        assert_eq!(
            bearer(&router, "/api/query", &other.secret).await,
            StatusCode::OK
        );
        let (_, revoked) = send(Some(format!("form={key}&action=revoke&id={id}"))).await;
        assert!(revoked.contains("Token revoked.") && !revoked.contains("data-revoke="));
        assert_eq!(
            bearer(&router, "/api/query", secret).await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn suite_sessions_can_use_only_the_same_origin_browser_api() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::open(dir.path(), None, Some(PUBLIC), Some(suite()), None).unwrap();
        let router = protected(&auth);
        let cookie = suite_cookie();
        for (path, origin, invalid_token, expected) in [
            ("/api/query", Some(PUBLIC), false, StatusCode::OK),
            ("/api/future/action", Some(PUBLIC), false, StatusCode::OK),
            (
                "/api-other/action",
                Some(PUBLIC),
                false,
                StatusCode::UNAUTHORIZED,
            ),
            ("/api/reprocess", Some(PUBLIC), false, StatusCode::OK),
            ("/api/move-logs", Some(PUBLIC), false, StatusCode::OK),
            ("/api/move-logs", None, false, StatusCode::UNAUTHORIZED),
            (
                "/api/query",
                Some("https://other.test"),
                false,
                StatusCode::UNAUTHORIZED,
            ),
            ("/api/query", None, false, StatusCode::UNAUTHORIZED),
            ("/api/query", Some(PUBLIC), true, StatusCode::UNAUTHORIZED),
            ("/manifest", Some(PUBLIC), false, StatusCode::UNAUTHORIZED),
            ("/receive", Some(PUBLIC), false, StatusCode::UNAUTHORIZED),
            ("/align", Some(PUBLIC), false, StatusCode::UNAUTHORIZED),
            ("/mcp", Some(PUBLIC), false, StatusCode::UNAUTHORIZED),
        ] {
            let mut request = Request::post(path).header("Cookie", &cookie);
            if let Some(origin) = origin {
                request = request.header("Origin", origin);
            }
            if invalid_token {
                request = request.header("Authorization", "Bearer bad");
            }
            let response = router
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{path}, {origin:?}");
            if path == "/mcp" {
                assert_eq!(
                    response.headers()["www-authenticate"],
                    r#"Bearer resource_metadata="https://logs.test/.well-known/oauth-protected-resource""#
                );
            }
        }
        let page = router
            .oneshot(
                Request::get("/tokens")
                    .header("Cookie", cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(page.status(), StatusCode::OK);
    }
}
