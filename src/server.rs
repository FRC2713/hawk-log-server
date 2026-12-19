//! `hawk-scope serve`: the shared library over HTTP.
//!
//! Every `/v1` response uses the CLI envelope `{"api_version":1,"ok":...}`. `/v1` and
//! `/mcp` need `Authorization: Bearer <token>`: a personal token from `hawk-scope
//! token create` or the token page, or an OAuth access token. The server listens on
//! loopback by default; put it behind a TLS proxy to share it. With a public address
//! and the suite sign-in, the Hawk suite gateway's signed session guards the two
//! browser pages, `/oauth/authorize` and `/tokens`; see [`oauth`] and [`suite`].
//! `/health` needs nothing, for the proxy and monitoring.
mod mcp;
mod oauth;
mod suite;

pub use suite::SuiteSignIn;

use crate::core::{
    Control, Error, Library, Result,
    access::Bearer,
    history::{Search, Submission},
    knowledge::SaveRequest,
    query::Limits,
    sync::{Operation, OperationOutcome},
};
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{io::AsyncWriteExt, sync::Semaphore};

/// Largest original log accepted for upload.
const MAX_ORIGINAL_BYTES: u64 = 4 << 30;
/// How long a verified token is trusted before it is checked again. Tokens revoked
/// on the token page stop at once; revocation through the CLI takes up to this long.
const TOKEN_TTL: Duration = Duration::from_secs(60);
/// How long a change set stays available for download.
const CHANGE_SET_TTL: Duration = Duration::from_secs(3600);
const QUERY_TIMEOUT: Duration = Duration::from_secs(120);
const WRITE_TIMEOUT: Duration = Duration::from_secs(1800);

#[derive(Debug, Clone)]
pub struct ServerOptions {
    pub library: PathBuf,
    pub listen: SocketAddr,
    /// Uploads and change sets waiting for download.
    pub work: PathBuf,
    /// Queries that may run at once; each can use up to the query memory limit.
    pub query_slots: usize,
    /// The address people and MCP clients use, such as `https://scope.example.org`.
    /// OAuth sign-in needs it.
    pub public_url: Option<String>,
    /// How to check the suite gateway's session. Without it, OAuth sign-in and the
    /// token page are off.
    pub suite: Option<SuiteSignIn>,
}

impl ServerOptions {
    /// Loopback-only options without OAuth sign-in.
    pub fn new(library: PathBuf, listen: SocketAddr, work: PathBuf) -> Self {
        Self {
            library,
            listen,
            work,
            query_slots: 2,
            public_url: None,
            suite: None,
        }
    }
}

struct AppState {
    library: Library,
    work: PathBuf,
    queries: Semaphore,
}

/// Authentication shared by both HTTP servers. Only the access database is
/// opened here. No analytics connection can query the token store.
#[derive(Clone)]
pub struct Auth(Arc<AuthState>);

struct AuthState {
    library: Library,
    native: bool,
    local_browser_port: Option<u16>,
    local_hash: Option<String>,
    /// Verified tokens by secret hash.
    tokens: Mutex<HashMap<String, (Instant, Bearer)>>,
    public_url: Option<String>,
    suite: Option<suite::Verifier>,
    oauth: oauth::Pending,
}

impl Auth {
    /// Use a single local token without a team gateway.
    pub fn local(root: &std::path::Path, token: &str) -> Result<Self> {
        Self::native(root, Some(token), None, None, None)
    }

    /// The gateway and personal credentials both work without a shared token.
    pub fn native(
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
                "Set HAWK_NATIVE_TOKEN to a random token of at least 16 printable ASCII characters without spaces.",
            ));
        }
        let public_url = public_url.map(crate::remote::address).transpose()?;
        if suite.is_some() != public_url.is_some() {
            return Err(Error::new(
                "invalid_arguments",
                "For team sign-in, supply --public-url, --suite-issuer, --suite-team and --suite-public-key together.",
            ));
        }
        let suite = suite.as_ref().map(suite::Verifier::new).transpose()?;
        let library = Library::open(root)?;
        if local_browser_port.is_none()
            && local_token.is_none()
            && suite.is_none()
            && !library.tokens(None)?.iter().any(|t| t.revoked_ms.is_none())
        {
            return Err(Error::new(
                "invalid_token",
                "Create a token with token create --name Laptop, set HAWK_NATIVE_TOKEN or configure team sign-in.",
            ));
        }
        Ok(Self(Arc::new(AuthState {
            library,
            native: true,
            local_browser_port,
            local_hash: local_token.map(crate::core::access::hash),
            tokens: Mutex::new(HashMap::new()),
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

/// A running server; dropping it does not stop it, call [`RunningServer::stop`].
pub struct RunningServer {
    pub address: SocketAddr,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<Result<()>>>,
}
impl RunningServer {
    pub fn stop(mut self) -> Result<()> {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        self.join()
    }
    fn join(&mut self) -> Result<()> {
        match self.thread.take().map(|t| t.join()) {
            Some(Ok(result)) => result,
            Some(Err(_)) => Err(Error::new("internal", "Server thread panicked")),
            None => Ok(()),
        }
    }
}

/// Start serving on a background thread.
pub fn start(options: ServerOptions) -> Result<RunningServer> {
    if !options.library.join("catalog.sqlite").is_file() {
        return Err(Error::new(
            "missing_library",
            "Choose an existing library to share",
        ));
    }
    if options.query_slots == 0 {
        return Err(Error::new(
            "invalid_arguments",
            "Allow at least one query at a time",
        ));
    }
    let public_url = options
        .public_url
        .map(|url| url.trim_end_matches('/').to_owned())
        .map(|url| {
            let host = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))
                .unwrap_or_default();
            if host.is_empty() || host.contains(['/', '?', '#']) {
                Err(Error::new(
                    "invalid_arguments",
                    "Give the public address without a path, such as https://scope.example.org",
                ))
            } else {
                Ok(url)
            }
        })
        .transpose()?;
    let suite = options
        .suite
        .as_ref()
        .map(suite::Verifier::new)
        .transpose()?;
    if suite.is_some() && public_url.is_none() {
        return Err(Error::new(
            "invalid_arguments",
            "Sign-in needs the public address too; add --public-url",
        ));
    }
    for directory in ["uploads", "changes"] {
        std::fs::create_dir_all(options.work.join(directory))?;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let listener = runtime.block_on(tokio::net::TcpListener::bind(options.listen))?;
    let address = listener.local_addr()?;
    let library = Library::open(&options.library)?;
    let auth = Auth(Arc::new(AuthState {
        library: library.clone(),
        native: false,
        local_browser_port: None,
        local_hash: None,
        tokens: Mutex::new(HashMap::new()),
        public_url,
        suite,
        oauth: oauth::Pending::default(),
    }));
    let state = Arc::new(AppState {
        library,
        work: options.work,
        queries: Semaphore::new(options.query_slots),
    });
    let (shutdown, stopped) = tokio::sync::oneshot::channel::<()>();
    let thread = std::thread::spawn(move || {
        runtime.block_on(async move {
            axum::serve(listener, auth.protect(router(state)))
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .map_err(Error::from)
        })
    });
    Ok(RunningServer {
        address,
        shutdown: Some(shutdown),
        thread: Some(thread),
    })
}

/// Serve until `stop` is set, for example by the caller's Ctrl+C handler.
pub fn serve(options: ServerOptions, stop: &std::sync::atomic::AtomicBool) -> Result<()> {
    let server = start(options)?;
    eprintln!("Sharing on http://{}", server.address);
    while !stop.load(std::sync::atomic::Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(200));
    }
    server.stop()
}

fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/v1/status", get(status))
        .route("/v1/runtime", get(runtime))
        .route("/v1/catalog/{kind}", get(catalog))
        .route("/v1/merge", get(merge_catalog))
        .route("/v1/schema", get(schema))
        .route("/v1/names", get(names))
        .route("/v1/fields", get(fields))
        .route("/v1/search", get(search))
        .route("/v1/query", post(query))
        .route("/v1/history", get(history_search))
        .route("/v1/history/{id}", get(history_get))
        .route("/v1/history/{id}/rerun", post(history_rerun))
        .route("/v1/knowledge", get(knowledge_search).post(knowledge_save))
        .route("/v1/knowledge/{id}", get(knowledge_get))
        .route("/v1/knowledge/operations/{id}", get(knowledge_operation))
        .route(
            "/v1/originals/{sha256}",
            put(upload).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/v1/operations",
            post(operations).layer(DefaultBodyLimit::max(64 << 20)),
        )
        .route("/v1/changes", get(changes))
        .route("/v1/changes/{id}/{*path}", get(change_file))
        .route(
            "/mcp",
            post(mcp::handle).get(mcp::no_stream).delete(mcp::no_stream),
        )
        .with_state(state)
}

/// Answers once the server is listening with its library open. The revision is the
/// commit a release build came from, so a deployment can confirm what's running.
async fn health() -> Response {
    let revision = option_env!("HAWK_SCOPE_REVISION").unwrap_or("unknown");
    Json(json!({"status": "ok", "revision": revision})).into_response()
}

fn status_for(code: &str) -> StatusCode {
    match code {
        "unauthorized" => StatusCode::UNAUTHORIZED,
        "missing_entity" | "missing_library" | "not_found" => StatusCode::NOT_FOUND,
        "conflict" | "stale_revision" | "stale_candidate" | "stale_cursor" | "push_required"
        | "operation_reused" | "replica_diverged" => StatusCode::CONFLICT,
        "cancelled" => StatusCode::SERVICE_UNAVAILABLE,
        "timeout" => StatusCode::GATEWAY_TIMEOUT,
        "database" | "io" | "disk_full" | "indeterminate" | "serialization" | "internal"
        | "commit_uncertain" | "publication_failed" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::BAD_REQUEST,
    }
}

fn envelope(result: Result<Value>) -> Response {
    match result {
        Ok(data) => Json(json!({"api_version":1,"ok":true,"data":data})).into_response(),
        Err(error) => {
            let status = status_for(&error.code);
            let mut response = (
                status,
                Json(json!({"api_version":1,"ok":false,"error":error})),
            )
                .into_response();
            if status == StatusCode::UNAUTHORIZED {
                response
                    .headers_mut()
                    .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            }
            response
        }
    }
}

fn value<T: Serialize>(v: T) -> Result<Value> {
    serde_json::to_value(v).map_err(|e| Error::new("serialization", e))
}

/// Cancels the work when the client disconnects before it finishes.
struct CancelOnDrop(Option<Control>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(control) = self.0.take() {
            control.cancel();
        }
    }
}

/// Run library work on a blocking thread with a deadline.
async fn blocking<T: Serialize + Send + 'static>(
    state: &Arc<AppState>,
    timeout: Duration,
    work: impl FnOnce(&Library, &Control) -> Result<T> + Send + 'static,
) -> Result<Value> {
    let control = Control::try_new(timeout)?;
    let mut guard = CancelOnDrop(Some(control.clone()));
    let library = state.library.clone();
    let result = tokio::task::spawn_blocking(move || work(&library, &control).and_then(value))
        .await
        .map_err(|e| Error::new("internal", e));
    guard.0 = None;
    result?
}

/// Run quick access-store work (tokens, OAuth clients) on a blocking thread.
async fn access<T: Send + 'static>(
    state: &Arc<AuthState>,
    work: impl FnOnce(&Library) -> Result<T> + Send + 'static,
) -> Result<T> {
    let library = state.library.clone();
    tokio::task::spawn_blocking(move || work(&library))
        .await
        .map_err(|e| Error::new("internal", e))?
}

/// A 401 that tells OAuth clients where to find sign-in.
fn unauthorized(state: &AuthState, message: &str) -> Response {
    let mut response = envelope(Err(Error::new("unauthorized", message)));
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

// Only these native UI requests accept a browser session. Transfers into the
// server, explicit alignment and MCP always require bearer credentials.
fn browser_api(path: &str) -> bool {
    matches!(
        path,
        "/catalog" | "/logs" | "/metadata" | "/query" | "/build-query" | "/push"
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
        && headers.get("x-hawk-scope").is_some_and(|v| v == "browser")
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
    if state.native
        && request.method() == axum::http::Method::POST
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
        return unauthorized(&state, "Sign in with a Hawk Scope token");
    };
    let key = crate::core::access::hash(&secret);
    if state.local_hash.as_ref() == Some(&key) {
        return next.run(request).await;
    }
    let cached = state
        .tokens
        .lock()
        .expect("token cache lock")
        .get(&key)
        .filter(|(verified, _)| verified.elapsed() < TOKEN_TTL)
        .map(|(_, bearer)| bearer.clone());
    let bearer = match cached {
        Some(bearer) => bearer,
        None => match access(&state, move |l| l.verify_token(&secret)).await {
            Ok(Some(bearer)) => {
                if !state.native {
                    state
                        .tokens
                        .lock()
                        .expect("token cache lock")
                        .insert(key, (Instant::now(), bearer.clone()));
                }
                bearer
            }
            Ok(None) => return unauthorized(&state, "This token isn't valid. Sign in again"),
            Err(error) => return envelope(Err(error)),
        },
    };
    if state.native && bearer.oauth && browser_api(request.uri().path()) {
        return (StatusCode::FORBIDDEN, "Use a personal token for this API.").into_response();
    }
    request.extensions_mut().insert(bearer);
    next.run(request).await
}

/// Forget cached tokens, so a revocation takes effect at once.
fn forget_token(state: &AuthState, token_id: &str) {
    state
        .tokens
        .lock()
        .expect("token cache lock")
        .retain(|_, (_, bearer)| bearer.token_id != token_id);
}

async fn merge_catalog(State(state): State<Arc<AppState>>) -> Response {
    envelope(blocking(&state, QUERY_TIMEOUT, |l, c| l.merge_catalog(c)).await)
}

async fn status(State(state): State<Arc<AppState>>) -> Response {
    envelope(blocking(&state, QUERY_TIMEOUT, |l, c| l.sync_status(c)).await)
}

async fn runtime(State(state): State<Arc<AppState>>) -> Response {
    envelope(blocking(&state, QUERY_TIMEOUT, |l, c| l.runtime_info(c)).await)
}

#[derive(Deserialize)]
struct RobotFilter {
    robot: Option<String>,
}

async fn catalog(
    State(state): State<Arc<AppState>>,
    Path(kind): Path<String>,
    Query(filter): Query<RobotFilter>,
) -> Response {
    envelope(
        blocking(&state, QUERY_TIMEOUT, move |l, c| {
            l.discover(&kind, filter.robot.as_deref(), c)
        })
        .await,
    )
}

async fn schema(State(state): State<Arc<AppState>>, Query(filter): Query<RobotFilter>) -> Response {
    envelope(
        blocking(&state, QUERY_TIMEOUT, move |l, c| {
            let robot = filter
                .robot
                .ok_or_else(|| Error::new("invalid_arguments", "Choose a robot"))?;
            robot_schema(l, robot, c)
        })
        .await,
    )
}

fn robot_schema(l: &Library, robot: String, c: &Control) -> Result<Value> {
    if l.discover("robots", Some(&robot), c)?.rows.is_empty() {
        return Err(Error::new("missing_entity", "Robot does not exist"));
    }
    Ok(json!({
        "relation": format!("lake.raw.robot_{robot}"),
        "fields": l.discover("fields", Some(&robot), c)?,
        "signal_names": l.discover("signal_names", Some(&robot), c)?,
    }))
}

async fn names(State(state): State<Arc<AppState>>, Query(filter): Query<RobotFilter>) -> Response {
    envelope(
        blocking(&state, QUERY_TIMEOUT, move |l, c| {
            l.readable_names(filter.robot.as_deref(), c)
        })
        .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldQuery {
    robot: String,
    text: String,
    limit: Option<usize>,
}

async fn fields(State(state): State<Arc<AppState>>, Query(q): Query<FieldQuery>) -> Response {
    envelope(
        blocking(&state, QUERY_TIMEOUT, move |l, c| {
            l.find_fields(&q.robot, &q.text, q.limit.unwrap_or(20), c)
        })
        .await,
    )
}

#[derive(Deserialize)]
struct SessionSearch {
    text: String,
    robot: Option<String>,
}

async fn search(State(state): State<Arc<AppState>>, Query(q): Query<SessionSearch>) -> Response {
    envelope(
        blocking(&state, QUERY_TIMEOUT, move |l, c| {
            l.search_sessions(&q.text, q.robot.as_deref(), c)
        })
        .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryRequest {
    sql: String,
    max_rows: Option<usize>,
    max_bytes: Option<usize>,
    /// 1–120 seconds; 120 when omitted.
    timeout_seconds: Option<u64>,
    name: Option<String>,
    robot: Option<String>,
    session: Option<String>,
    source: Option<String>,
}

enum Execution {
    New(QueryRequest),
    /// Run a history record's SQL and limits again, linked to that record.
    Rerun(String),
}

/// Run a query in a query slot. Returns the CLI envelope, with `history_save` beside
/// `data`, or the error.
async fn execute(state: &Arc<AppState>, execution: Execution) -> Result<Value> {
    let timeout = match &execution {
        Execution::New(QueryRequest {
            timeout_seconds: Some(seconds),
            ..
        }) => Duration::from_secs(*seconds),
        _ => QUERY_TIMEOUT,
    };
    if timeout.is_zero() || timeout > QUERY_TIMEOUT {
        return Err(Error::new(
            "invalid_arguments",
            "Use a timeout between 1 and 120 seconds",
        ));
    }
    let _slot = state
        .queries
        .acquire()
        .await
        .map_err(|_| Error::new("internal", "Query slots closed"))?;
    let mut both = blocking(state, timeout, move |l, c| {
        let submission = match execution {
            Execution::New(request) => {
                let defaults = Limits::default();
                let mut submission = Submission::new(
                    request.sql,
                    "api",
                    Limits {
                        rows: request.max_rows.unwrap_or(defaults.rows),
                        bytes: request.max_bytes.unwrap_or(defaults.bytes),
                    },
                );
                submission.name = request.name;
                submission.requested_context.robot_id = request.robot;
                submission.requested_context.session_id = request.session;
                submission.requested_context.source_id = request.source;
                submission
            }
            Execution::Rerun(id) => {
                let record = l.history_get(&id, c)?;
                let mut submission = Submission::new(record.sql, "api", record.limits);
                submission.name = record.name;
                submission.source_history_id = Some(id);
                submission.requested_context = record.requested_context;
                submission
            }
        };
        let result = l.submit_query(submission, c)?;
        let history = result.history_save.clone();
        Ok(json!({"result": value(result)?, "history_save": history}))
    })
    .await?;
    let history = both["history_save"].take();
    let mut envelope = json!({"api_version":1,"ok":true,"data":both["result"].take()});
    if !history.is_null() {
        envelope["history_save"] = history;
    }
    Ok(envelope)
}

fn executed(result: Result<Value>) -> Response {
    match result {
        Ok(envelope) => Json(envelope).into_response(),
        Err(error) => envelope(Err(error)),
    }
}

async fn query(State(state): State<Arc<AppState>>, Json(request): Json<QueryRequest>) -> Response {
    executed(execute(&state, Execution::New(request)).await)
}

async fn history_rerun(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    executed(execute(&state, Execution::Rerun(id)).await)
}

#[derive(Deserialize)]
struct HistoryQuery {
    #[serde(default)]
    text: String,
    outcome: Option<String>,
    robot: Option<String>,
    session: Option<String>,
    source: Option<String>,
    before: Option<String>,
    limit: Option<usize>,
}

impl From<HistoryQuery> for Search {
    fn from(q: HistoryQuery) -> Self {
        Search {
            text: q.text,
            outcome: q.outcome,
            robot_id: q.robot,
            session_id: q.session,
            source_id: q.source,
            before: q.before,
            limit: q.limit.unwrap_or(20),
        }
    }
}

async fn history_search(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HistoryQuery>,
) -> Response {
    envelope(
        blocking(&state, QUERY_TIMEOUT, move |l, c| {
            l.history_search(&q.into(), c)
        })
        .await,
    )
}

async fn history_get(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    envelope(blocking(&state, QUERY_TIMEOUT, move |l, c| l.history_get(&id, c)).await)
}

#[derive(Deserialize)]
struct KnowledgeQuery {
    #[serde(default)]
    text: String,
    robot: Option<String>,
    season: Option<i32>,
    #[serde(default)]
    all: bool,
    limit: Option<usize>,
}

async fn knowledge_search(
    State(state): State<Arc<AppState>>,
    Query(q): Query<KnowledgeQuery>,
) -> Response {
    envelope(
        blocking(&state, QUERY_TIMEOUT, move |l, c| {
            l.knowledge_search(
                &q.text,
                q.robot.as_deref(),
                q.season,
                q.all,
                q.limit.unwrap_or(20),
                c,
            )
        })
        .await,
    )
}

async fn knowledge_get(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    envelope(blocking(&state, QUERY_TIMEOUT, move |l, c| l.knowledge_get(&id, c)).await)
}

async fn knowledge_operation(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    envelope(
        blocking(&state, QUERY_TIMEOUT, move |l, c| {
            l.knowledge_operation(&id, c)
        })
        .await,
    )
}

async fn knowledge_save(
    State(state): State<Arc<AppState>>,
    Json(request): Json<SaveRequest>,
) -> Response {
    envelope(
        blocking(&state, QUERY_TIMEOUT, move |l, c| {
            l.knowledge_save(&request, c)
        })
        .await,
    )
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Store an original log by its SHA-256, verifying the content on the way in.
async fn upload(
    State(state): State<Arc<AppState>>,
    Path(digest): Path<String>,
    body: Body,
) -> Response {
    envelope(store_upload(&state, &digest, body).await)
}

async fn store_upload(state: &AppState, digest: &str, body: Body) -> Result<Value> {
    if !valid_digest(digest) {
        return Err(Error::new(
            "invalid_arguments",
            "Name the upload by its lowercase SHA-256",
        ));
    }
    let target = state.work.join("uploads").join(digest);
    if target.is_file() {
        return Ok(json!({"status":"present","sha256":digest}));
    }
    let partial = state
        .work
        .join("uploads")
        .join(format!("{digest}.{}.part", uuid::Uuid::new_v4().simple()));
    let mut file = tokio::fs::File::create(&partial).await?;
    let mut hash = Sha256::new();
    let mut length = 0u64;
    let mut stream = body.into_data_stream();
    let written = async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| Error::new("io", e))?;
            length += chunk.len() as u64;
            if length > MAX_ORIGINAL_BYTES {
                return Err(Error::new(
                    "invalid_arguments",
                    "Original logs are limited to 4 GiB",
                ));
            }
            hash.update(&chunk);
            file.write_all(&chunk).await?;
        }
        file.sync_all().await?;
        Ok(())
    }
    .await;
    drop(file);
    let finished = written.and_then(|()| {
        if format!("{:x}", hash.finalize()) == digest {
            Ok(())
        } else {
            Err(Error::new(
                "invalid_arguments",
                "The upload doesn't match its SHA-256",
            ))
        }
    });
    if let Err(error) = finished {
        let _ = tokio::fs::remove_file(&partial).await;
        return Err(error);
    }
    if tokio::fs::rename(&partial, &target).await.is_err() {
        // Another upload of the same content finished first.
        let _ = tokio::fs::remove_file(&partial).await;
        if !target.is_file() {
            return Err(Error::new("io", "Could not store the upload"));
        }
    }
    Ok(json!({"status":"stored","sha256":digest,"byte_length":length}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PushedOperation {
    operation_id: String,
    operation: Operation,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Push {
    operations: Vec<PushedOperation>,
}
#[derive(Serialize)]
struct PushResult {
    operation_id: String,
    #[serde(flatten)]
    outcome: OperationOutcome,
}

/// Replay pushed edits in order. A transient failure stops the batch; the edits
/// after it are not attempted and can be pushed again.
async fn operations(State(state): State<Arc<AppState>>, Json(push): Json<Push>) -> Response {
    let uploads = state.work.join("uploads");
    envelope(
        blocking(&state, WRITE_TIMEOUT, move |l, c| {
            let mut results = Vec::new();
            for pushed in push.operations {
                let original = match &pushed.operation {
                    Operation::Import(import) if valid_digest(&import.sha256) => {
                        Some(uploads.join(&import.sha256)).filter(|p| p.is_file())
                    }
                    _ => None,
                };
                let outcome = match l.apply_operation(
                    &pushed.operation_id,
                    &pushed.operation,
                    original.as_deref(),
                    c,
                ) {
                    Ok(outcome) => outcome,
                    Err(error) => return Ok(json!({"results": results, "stopped": error})),
                };
                if let Some(original) = original {
                    let _ = std::fs::remove_file(original);
                }
                results.push(PushResult {
                    operation_id: pushed.operation_id,
                    outcome,
                });
            }
            Ok(json!({ "results": results }))
        })
        .await,
    )
}

#[derive(Deserialize)]
struct ChangesQuery {
    after: Option<i64>,
}

async fn changes(State(state): State<Arc<AppState>>, Query(q): Query<ChangesQuery>) -> Response {
    let root = state.work.join("changes");
    envelope(
        blocking(&state, WRITE_TIMEOUT, move |l, c| {
            remove_expired(&root);
            let id = uuid::Uuid::new_v4().simple().to_string();
            let set = l.export_changes(q.after, &root.join(&id), c)?;
            Ok(json!({"change_id": id, "change_set": set}))
        })
        .await,
    )
}

fn remove_expired(root: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let expired = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > CHANGE_SET_TTL);
        if expired {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

async fn change_file(
    State(state): State<Arc<AppState>>,
    Path((id, path)): Path<(String, String)>,
) -> Response {
    let safe = id.len() == 32
        && id.bytes().all(|b| b.is_ascii_hexdigit())
        && path.split('/').all(|part| {
            !part.is_empty() && part != "." && part != ".." && !part.contains(['\\', ':'])
        });
    let not_found = || {
        envelope(Err(Error::new(
            "not_found",
            "This change set has expired. Pull again",
        )))
    };
    if !safe {
        return not_found();
    }
    let file = state.work.join("changes").join(id).join(path);
    match tokio::fs::File::open(&file).await {
        Ok(file) => {
            let body = Body::from_stream(tokio_util::io::ReaderStream::new(file));
            ([(header::CONTENT_TYPE, "application/octet-stream")], body).into_response()
        }
        Err(_) => not_found(),
    }
}
