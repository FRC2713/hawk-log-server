//! Authentication and authorization for the HTTP and Quack endpoints.
mod oauth;
mod options;
mod suite;
use crate::core::{Error, Result, access::AccessStore};
use axum::{
    Json, Router,
    extract::{Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
pub use options::Options;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
pub use suite::SuiteSignIn;
#[derive(Clone)]
pub struct Auth(Arc<AuthState>);

struct AuthState {
    library: AccessStore,
    local_browser_port: Option<u16>,
    local_hash: Option<String>,
    public_url: Option<String>,
    suite: Option<suite::Verifier>,
    oauth: oauth::Pending,
}

impl Auth {
    /// Use a single local token without a team gateway.
    #[cfg(test)]
    pub fn local(root: &std::path::Path, token: &str) -> Result<Self> {
        Self::open(root, Some(token), None, None, None)
    }

    /// The gateway and personal credentials both work without a shared token.
    pub fn open(
        root: &std::path::Path,
        local_token: Option<&str>,
        public_url: Option<&str>,
        suite: Option<SuiteSignIn>,
        local_browser_port: Option<u16>,
    ) -> Result<Self> {
        if local_browser_port.is_some() && (suite.is_some() || public_url.is_some()) {
            return Err(Error::new(
                "invalid_arguments",
                "Local browser access cannot be used with team sign-in.",
            ));
        }
        if local_token.is_some_and(|t| t.len() < 16 || !t.bytes().all(|b| b.is_ascii_graphic())) {
            return Err(Error::new(
                "invalid_token",
                "Set HAWK_LOG_TOKEN to a random token of at least 16 printable ASCII characters without spaces.",
            ));
        }
        let public_url = public_url.map(crate::core::address).transpose()?;
        if suite.is_some() != public_url.is_some() {
            return Err(Error::new(
                "invalid_arguments",
                "For team sign-in, supply --public-url, --suite-issuer, --suite-team and --suite-public-key together.",
            ));
        }
        let suite = suite.as_ref().map(suite::Verifier::new).transpose()?;
        let library = AccessStore::open(root)?;
        if local_browser_port.is_none()
            && local_token.is_none()
            && suite.is_none()
            && !library.tokens(None)?.iter().any(|t| t.revoked_ms.is_none())
        {
            return Err(Error::new(
                "invalid_token",
                "Create a token with token create --name Laptop, set HAWK_LOG_TOKEN or configure team sign-in.",
            ));
        }
        Ok(Self(Arc::new(AuthState {
            library,
            local_browser_port,
            local_hash: local_token.map(crate::core::access::hash),
            public_url,
            suite,
            oauth: oauth::Pending::default(),
        })))
    }

    pub fn has_local_browser(&self) -> bool {
        self.0.local_browser_port.is_some()
    }

    pub fn has_suite(&self) -> bool {
        self.0.suite.is_some()
    }

    /// For Quack's blocking thread. The server calculates the digest itself,
    /// and checks the token on each query so revocation takes effect immediately.
    pub fn accepts_hash(&self, hash: &str) -> bool {
        self.0.local_hash.as_deref() == Some(hash)
            || self
                .0
                .library
                .verify_token_hash(hash)
                .is_ok_and(|b| b.is_some())
    }

    pub fn protect(&self, protected: Router) -> Router {
        protected
            .route_layer(middleware::from_fn_with_state(self.0.clone(), authorize))
            .merge(oauth::routes().with_state(self.0.clone()))
            .route("/health", get(health))
    }
}

/// Answers once the server is listening with its library open. The revision is the
/// commit a release build came from, so a deployment can confirm what's running.
async fn health() -> Response {
    let revision = option_env!("HAWK_LOG_REVISION").unwrap_or("unknown");
    Json(json!({"status": "ok", "revision": revision})).into_response()
}
/// Run quick access-store work (tokens, OAuth clients) on a blocking thread.
async fn access<T: Send + 'static>(
    state: &Arc<AuthState>,
    work: impl FnOnce(&AccessStore) -> Result<T> + Send + 'static,
) -> Result<T> {
    let library = state.library.clone();
    tokio::task::spawn_blocking(move || work(&library))
        .await
        .map_err(|e| Error::new("internal", e))?
}

/// A 401 that tells OAuth clients where to find sign-in.
fn unauthorized(state: &AuthState, message: &str) -> Response {
    let mut response = (StatusCode::UNAUTHORIZED, message.to_owned()).into_response();
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    if let Some(public) = &state.public_url {
        let challenge =
            format!("Bearer resource_metadata=\"{public}/.well-known/oauth-protected-resource\"");
        if let Ok(value) = HeaderValue::from_str(&challenge) {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, value);
        }
    }
    response
}

// Only these browser requests accept a browser session. Transfers into the
// server, explicit alignment and MCP always require bearer credentials.
fn browser_api(path: &str) -> bool {
    matches!(
        path,
        "/catalog"
            | "/logs"
            | "/metadata"
            | "/move-logs"
            | "/reprocess"
            | "/query"
            | "/build-query"
            | "/push"
    )
}

fn local_browser_request(request: &Request, port: u16) -> bool {
    let headers = request.headers();
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    let Ok(authority) = host.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    matches!(authority.host(), "127.0.0.1" | "localhost")
        && authority.port_u16().unwrap_or(80) == port
        && !host.contains('@')
        && request
            .extensions()
            .get::<axum::extract::ConnectInfo<SocketAddr>>()
            .is_some_and(|peer| peer.0.ip().is_loopback())
        && headers
            .get(header::ORIGIN)
            .is_some_and(|v| v == format!("http://{host}").as_str())
        && headers
            .get("x-hawk-log-server")
            .is_some_and(|v| v == "browser")
        && headers
            .get("sec-fetch-site")
            .is_none_or(|v| v == "same-origin")
        && !headers
            .keys()
            .any(|name| name == header::FORWARDED || name.as_str().starts_with("x-forwarded-"))
}

async fn authorize(
    State(state): State<Arc<AuthState>>,
    mut request: Request,
    next: Next,
) -> Response {
    // Browser sessions are ambient credentials. Require a same-origin POST
    // and never downgrade a failed explicit token or an MCP request to cookies.
    if request.method() == axum::http::Method::POST
        && browser_api(request.uri().path())
        && !request.headers().contains_key(header::AUTHORIZATION)
    {
        if state
            .local_browser_port
            .is_some_and(|port| local_browser_request(&request, port))
        {
            return next.run(request).await;
        }
        if let Some(public) = &state.public_url
            && request
                .headers()
                .get(header::ORIGIN)
                .is_some_and(|v| v == public.as_str())
            && let Some(person) = state
                .suite
                .as_ref()
                .and_then(|s| s.person(request.headers()))
        {
            request.extensions_mut().insert(person);
            return next.run(request).await;
        }
    }
    let secret = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_owned);
    let Some(secret) = secret else {
        return unauthorized(&state, "Sign in with a Hawk Log Server token");
    };
    let key = crate::core::access::hash(&secret);
    if state.local_hash.as_ref() == Some(&key) {
        return next.run(request).await;
    }
    let bearer = match access(&state, move |store| store.verify_token_hash(&key)).await {
        Ok(Some(bearer)) => bearer,
        Ok(None) => return unauthorized(&state, "This token isn't valid. Sign in again"),
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, error.message).into_response(),
    };
    if bearer.oauth && request.uri().path() != "/mcp" {
        return (StatusCode::FORBIDDEN, "Use a personal token for this API.").into_response();
    }
    next.run(request).await
}
