mod auth;
mod core;
mod frames;
mod mcp;

use crate::core::{
    Error, Result,
    feedback::FeedbackStore,
    store::{
        DatabaseOptions, Entry, MAX_METADATA, MAX_QUACK_CONNECTIONS, MAX_UPLOAD, Metadata,
        QuackOptions, Reader, Remote, Store, Upload,
    },
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Query, Request, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

const DEFAULT_QUERY_SLOTS: u8 = 4;

#[derive(Parser)]
#[command(
    name = "hawk-log-server",
    version,
    about = "Store and query robot logs on a laptop or a team server"
)]
struct Options {
    /// Directory for logs, metadata and credentials.
    #[arg(long)]
    data: PathBuf,
    /// Also serve HTTP on this private IPv4 address with Suite sign-in.
    #[arg(long, default_value_t = Ipv4Addr::LOCALHOST)]
    bind: Ipv4Addr,
    #[arg(long, default_value_t = 8787)]
    port: u16,
    #[command(flatten)]
    auth: auth::Options,
    /// DuckDB worker threads shared by imports and queries.
    #[arg(
        long, env = "HAWK_LOG_THREADS",
        default_value_t = DatabaseOptions::default().threads,
        value_parser = clap::value_parser!(u16).range(1..=1024)
    )]
    threads: u16,
    /// DuckDB buffer budget in MiB, shared across connections.
    #[arg(
        long, env = "HAWK_LOG_MEMORY_MIB",
        default_value_t = DatabaseOptions::default().memory_mib,
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    memory_mib: u32,
    /// Maximum temporary disk space for DuckDB in MiB.
    #[arg(
        long, env = "HAWK_LOG_SPILL_MIB",
        default_value_t = DatabaseOptions::default().spill_mib,
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    spill_mib: u32,
    /// Concurrent browser and MCP reads.
    #[arg(
        long, env = "HAWK_LOG_QUERY_SLOTS", default_value_t = DEFAULT_QUERY_SLOTS,
        value_parser = clap::value_parser!(u8).range(1..)
    )]
    query_slots: u8,
    /// Accept read-only DuckDB clients on this port.
    #[arg(long, env = "HAWK_LOG_QUACK_PORT")]
    quack_port: Option<u16>,
    /// Also expose Quack over cleartext HTTP on --bind inside the WireGuard tunnel.
    #[arg(long, requires_all = ["bind", "quack_port", "public_url"])]
    quack_on_wireguard: bool,
    /// Maximum simultaneous connections when Quack is enabled.
    #[arg(
        long, env = "HAWK_LOG_QUACK_CONNECTIONS", default_value_t = 16,
        value_parser = clap::value_parser!(u16).range(1..=i64::from(MAX_QUACK_CONNECTIONS))
    )]
    quack_connections: u16,
    /// Directory containing signed httpfs and quack extensions for DuckDB 2.0.0.
    #[arg(long, requires = "quack_port", env = "HAWK_LOG_QUACK_EXTENSIONS")]
    quack_extensions: Option<PathBuf>,
    /// Destination for a manual push. Set HAWK_LOG_CLOUD_TOKEN separately.
    #[arg(long, env = "HAWK_LOG_CLOUD_URL")]
    cloud: Option<String>,
    /// Write originals and a metadata manifest to a new directory, then exit.
    #[arg(long, conflicts_with = "restore_from")]
    backup_to: Option<PathBuf>,
    /// Rebuild a new data directory from an existing backup, then exit.
    #[arg(long)]
    restore_from: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

/// Commands that run instead of the server, including while it is running.
#[derive(Subcommand)]
enum Command {
    /// Manage team credentials without starting the server.
    #[command(subcommand)]
    Token(auth::TokenCommand),
    /// Print all feedback from agents as JSON, oldest first.
    Feedback,
}

impl Options {
    /// The reply to print when a command was given instead of starting the server.
    fn run_command(&self) -> Result<Option<String>> {
        match &self.command {
            None => Ok(None),
            Some(Command::Token(command)) => command.run(&self.data).map(Some),
            Some(Command::Feedback) => {
                self.check_database()?;
                let reports = FeedbackStore::new(&self.data).reports()?;
                serde_json::to_string_pretty(&reports)
                    .map(Some)
                    .map_err(|e| Error::new("serialization", e))
            }
        }
    }

    fn check_database(&self) -> Result<()> {
        if self.data.join(core::DATABASE_FILE).is_file() {
            return Ok(());
        }
        Err(Error::new(
            "invalid_directory",
            "No server database in the selected directory.",
        ))
    }

    fn team_address(&self) -> Result<Option<Ipv4Addr>> {
        if self.bind == Ipv4Addr::LOCALHOST {
            return Ok(None);
        }
        if !self.auth.has_suite_config() {
            return Err(Error::new(
                "invalid_arguments",
                "Configure Suite sign-in before listening outside loopback.",
            ));
        }
        if !self.bind.is_private() && !self.bind.is_loopback() {
            return Err(Error::new(
                "invalid_arguments",
                "Choose a private IPv4 address for the team listener.",
            ));
        }
        Ok(Some(self.bind))
    }

    fn database(&self) -> DatabaseOptions {
        DatabaseOptions {
            threads: self.threads,
            memory_mib: self.memory_mib,
            spill_mib: self.spill_mib,
        }
    }
}

#[derive(Clone)]
struct App {
    db: Arc<Mutex<Store>>,
    readers: Arc<[Arc<Mutex<Reader>>]>,
    slots: Arc<Semaphore>,
    scout_pull: Arc<Semaphore>,
    video_pull: Arc<Semaphore>,
    frame_slots: Arc<Semaphore>,
    videos: Arc<Path>,
    feedback: FeedbackStore,
    cloud: Option<Arc<Remote>>,
    auth: auth::Auth,
}

impl App {
    #[cfg(test)]
    fn new(db: Store, auth: auth::Auth, cloud: Option<Remote>) -> Result<Self> {
        Self::with_query_slots(db, auth, cloud, DEFAULT_QUERY_SLOTS)
    }

    fn with_query_slots(
        db: Store,
        auth: auth::Auth,
        cloud: Option<Remote>,
        slots: u8,
    ) -> Result<Self> {
        let readers = (0..slots)
            .map(|_| db.reader().map(|r| Arc::new(Mutex::new(r))))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            readers: readers.into(),
            slots: Arc::new(Semaphore::new(usize::from(slots))),
            scout_pull: Arc::new(Semaphore::new(1)),
            video_pull: Arc::new(Semaphore::new(1)),
            // Each FFmpeg decode uses two threads. A contact sheet takes every slot.
            frame_slots: Arc::new(Semaphore::new(frames::DECODERS)),
            videos: db.video_dir().into(),
            feedback: db.feedback(),
            db: Arc::new(Mutex::new(db)),
            auth,
            cloud: cloud.map(Arc::new),
        })
    }

    fn router(self, quack_uri: &str) -> Router {
        let auth = self.auth.clone();
        let api = Router::new()
            .merge(mcp::router())
            // The gateway forwards this namespace unchanged. Only these POSTs
            // can use browser sessions. Keep token-only protocols outside it.
            .route("/api/logs", post(upload))
            .route("/api/scouting/missing", post(missing_scouting))
            .route("/api/frames", post(frames::handle))
            .route("/api/videos/missing", post(frames::pull::missing))
            .route("/api/videos/pull", post(frames::pull::handle))
            .route("/api/query", post(query))
            .route("/api/build-query", post(build_query))
            .route("/api/catalog", post(catalog))
            .route("/api/metadata", post(edit))
            .route("/api/robot-notes", post(robot_notes))
            .route("/api/move-logs", post(move_logs))
            .route("/api/reprocess", post(reprocess))
            .route("/api/push", post(push))
            .route("/align", post(align))
            .route("/manifest", post(manifest))
            .route("/receive", post(receive))
            .with_state(self);
        let mode = if auth.has_local_browser() {
            "local"
        } else if auth.has_suite() {
            "team"
        } else {
            "bearer"
        };
        let page = include_str!("web/index.html")
            .replace("{{mode}}", mode)
            .replace("{{quack}}", quack_uri);
        let script = include_str!("web/logs.js").replace(
            "<!--aligned-samples-->",
            include_str!("web/aligned_samples.sql").trim(),
        );
        auth.protect(api)
            .route("/console.css", get(async || asset("text/css", include_str!("web/console.css"))))
            .route("/console.js", get(async || asset("text/javascript", include_str!("web/console.js"))))
            .route("/preview.mjs", get(async || asset("text/javascript", include_str!("web/preview.mjs"))))
            .route("/match_links.mjs", get(async || asset("text/javascript", include_str!("web/match_links.mjs"))))
            .route("/match_imports.mjs", get(async || asset("text/javascript", include_str!("web/match_imports.mjs"))))
            .route("/logs.js", get(move || {
                let script = script.clone();
                async move { asset("text/javascript", script) }
            }))
            .route("/", get(move || {
                let page = page.clone();
                async move {
                    ([
                        ("cache-control", "no-store"),
                        ("content-security-policy", "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"),
                    ], Html(page))
                }
            }))
            .fallback(|req: Request| async move {
                let message = if req.uri().path().starts_with("/api/") {
                    "Unknown log server endpoint. Refresh the page and try again."
                } else {
                    "Page not found. Open the log server home page."
                };
                (StatusCode::NOT_FOUND, [("cache-control", "no-store")], message)
            })
    }
}

fn asset(kind: &'static str, body: impl IntoResponse) -> impl IntoResponse {
    (
        [
            ("content-type", kind),
            ("cache-control", "no-cache"),
            ("x-content-type-options", "nosniff"),
        ],
        body,
    )
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let options = Options::parse();
    if let Some(reply) = options.run_command()? {
        println!("{reply}");
        return Ok(());
    }
    let database = options.database();
    if let Some(from) = options.restore_from {
        println!(
            "Restored {} logs.",
            Store::restore_with_options(&from, &options.data, database)?
        );
        return Ok(());
    }
    if let Some(to) = &options.backup_to {
        options.check_database()?;
        println!(
            "Backed up {} logs.",
            Store::open_with_options(&options.data, database)?.backup(to)?
        );
        return Ok(());
    }
    let cloud = options
        .cloud
        .as_deref()
        .map(|url| {
            Remote::new(
                url,
                &std::env::var("HAWK_LOG_CLOUD_TOKEN").unwrap_or_default(),
            )
        })
        .transpose()?;
    let team = options.team_address()?;
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, options.port)).await?;
    let team_listener = if let Some(ip) = team {
        Some(tokio::net::TcpListener::bind((ip, listener.local_addr()?.port())).await?)
    } else {
        None
    };
    let auth = options
        .auth
        .open(&options.data, listener.local_addr()?.port())?;
    if auth.has_local_browser() {
        eprintln!("Local browser access enabled. Do not proxy this listener.");
    }
    let quack_uri = options.auth.quack_uri(options.quack_port)?;
    let (db, _quack) = if let Some(port) = options.quack_port {
        let extensions = match options.quack_extensions {
            Some(dir) => Some(dir),
            None => {
                let dir = std::env::current_exe()?.with_file_name("extensions");
                dir.try_exists()?.then_some(dir)
            }
        };
        let team = team.filter(|_| options.quack_on_wireguard);
        let (store, server) = Store::open_with_quack(
            &options.data,
            database,
            QuackOptions {
                port,
                team,
                max_connections: options.quack_connections,
                extensions,
                auth: auth.clone(),
            },
        )?;
        if let Some(ip) = team {
            eprintln!("DuckDB quack:{ip}:{port} (read-only)");
        }
        eprintln!("DuckDB quack:127.0.0.1:{port} (read-only)");
        (store, Some(server))
    } else {
        (Store::open_with_options(&options.data, database)?, None)
    };
    let app = App::with_query_slots(db, auth, cloud, options.query_slots)?;
    println!("Hawk Log Server http://{}", listener.local_addr()?);
    let service = app
        .router(&quack_uri)
        .into_make_service_with_connect_info::<SocketAddr>();
    let serve =
        |listener| axum::serve(listener, service.clone()).with_graceful_shutdown(shutdown());
    if let Some(other) = team_listener {
        eprintln!("Team HTTP listener {}", other.local_addr()?);
        tokio::try_join!(serve(listener), serve(other))?;
    } else {
        serve(listener).await?;
    }
    Ok(())
}
async fn shutdown() {
    #[cfg(windows)]
    let stop = tokio::signal::windows::ctrl_break();
    #[cfg(unix)]
    let stop = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate());
    #[cfg(any(windows, unix))]
    if let Ok(mut stop) = stop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => (),
            _ = stop.recv() => (),
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

async fn missing_scouting(State(app): State<App>, req: Request) -> Response {
    if let Err(response) = body(req, 0).await {
        return response;
    }
    reply(match app.read(|reader| reader.missing_scouting()).await {
        Ok(missing) if missing.keys.is_empty() => missing.search(),
        Ok(missing) => app.scout_download(move || missing.search()).await,
        Err(e) => Err(e),
    })
}

async fn upload(State(app): State<App>, req: Request) -> Response {
    let kind = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if kind == "application/json" || kind == "application/zip" {
        if req.headers().contains_key("content-encoding") {
            return (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Send the original ZIP or JSON.",
            )
                .into_response();
        }
        if kind == "application/zip" {
            return app
                .run(req, MAX_UPLOAD, |db, data| db.scout_zip(data))
                .await;
        }
        let data = match body(req, 1024).await {
            Ok(data) => data,
            Err(r) => return r,
        };
        let pull = match parse::<core::store::scouting::Pull>(&data) {
            Ok(pull) => pull,
            Err(e) => return reply::<()>(Err(e)),
        };
        return reply(
            match app.scout_download(move || Ok((pull.fetch()?, pull))).await {
                Ok((pair, pull)) => app.write(move |db| Ok(vec![pull.import(db, pair)?])).await,
                Err(e) => Err(e),
            },
        );
    }
    let Query(info) = match Query::<Upload>::try_from_uri(req.uri()) {
        Ok(q) => q,
        Err(e) => return e.into_response(),
    };
    let mut encodings = req.headers().get_all("content-encoding").iter();
    let gzip = match (encodings.next(), encodings.next()) {
        (None, None) => false,
        (Some(v), None) if v.as_bytes().eq_ignore_ascii_case(b"identity") => false,
        (Some(v), None) if v.as_bytes().eq_ignore_ascii_case(b"gzip") => true,
        _ => {
            return (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Send the original log or gzip.",
            )
                .into_response();
        }
    };
    app.run(req, MAX_UPLOAD, move |db, bytes| {
        if gzip {
            db.upload(info, &decode_upload(bytes, MAX_UPLOAD)?)
        } else {
            db.upload(info, bytes)
        }
    })
    .await
}

// Decode inside the blocking writer, before hashing or saving the original.
fn decode_upload(bytes: &[u8], limit: usize) -> Result<Vec<u8>> {
    let invalid = || Error::new("invalid_upload", "Invalid gzip data. Retry the upload.");
    let mut decoder = flate2::bufread::GzDecoder::new(bytes);
    let mut original = Vec::new();
    decoder
        .by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut original)
        .map_err(|_| invalid())?;
    if original.len() > limit {
        return Err(Error::new(
            "upload_too_large",
            "Choose a log up to 128 MiB.",
        ));
    }
    if !decoder.into_inner().is_empty() {
        return Err(invalid());
    }
    Ok(original)
}

async fn align(State(app): State<App>, req: Request) -> Response {
    app.run(req, 16 * 1024, |db, bytes| db.align(parse(bytes)?))
        .await
}

async fn build_query(State(app): State<App>, req: Request) -> Response {
    let bytes = match body(req, 16 * 1024).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    reply(
        app.read(move |reader| reader.build_query(parse(&bytes)?))
            .await,
    )
}

async fn query(State(app): State<App>, req: Request) -> Response {
    let bytes = match body(req, 16 * 1024).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    reply(
        app.read(move |reader| {
            reader.query(
                std::str::from_utf8(&bytes)
                    .map_err(|_| Error::new("invalid_sql", "Send SQL as UTF-8 text."))?,
            )
        })
        .await,
    )
}

async fn catalog(State(app): State<App>, req: Request) -> Response {
    if let Err(response) = body(req, 0).await {
        return response;
    }
    let cloud = app.cloud.clone();
    reply(
        app.read(move |reader| reader.catalog(cloud.as_deref()))
            .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    entry: Entry,
    expected: Metadata,
}

fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|e| Error::new("invalid_metadata", e))
}

async fn reprocess(State(app): State<App>, req: Request) -> Response {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reprocess {
        sha256: String,
    }
    app.run(req, 1024, |db, bytes| {
        let hash = parse::<Reprocess>(bytes)?.sha256;
        if let Some(row) = db.reprocess_scout(&hash)? {
            return Ok(row);
        }
        Ok(serde_json::json!(db.reprocess(&hash)?))
    })
    .await
}

async fn move_logs(State(app): State<App>, req: Request) -> Response {
    app.run(req, MAX_METADATA, |db, bytes| db.move_logs(parse(bytes)?))
        .await
}

async fn edit(State(app): State<App>, req: Request) -> Response {
    app.run(req, MAX_METADATA, |db, bytes| {
        let Edit { entry, expected } = parse(bytes)?;
        db.edit(entry, &expected)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RobotNotes {
    robot_id: String,
    expected: String,
    body: String,
}

async fn robot_notes(State(app): State<App>, req: Request) -> Response {
    app.run(req, MAX_METADATA, |db, bytes| {
        let notes: RobotNotes = parse(bytes)?;
        db.save_robot_notes(&notes.robot_id, &notes.expected, &notes.body)
    })
    .await
}

async fn manifest(State(app): State<App>, req: Request) -> Response {
    app.run(req, MAX_METADATA, |db, bytes| {
        let entries: Vec<Entry> = parse(bytes)?;
        if entries.len() > 64 {
            return Err(Error::new(
                "invalid_manifest",
                "Send no more than 64 logs at a time.",
            ));
        }
        entries
            .iter()
            .map(|entry| db.decide(entry))
            .collect::<Result<Vec<_>>>()
    })
    .await
}

async fn receive(State(app): State<App>, req: Request) -> Response {
    app.run(req, 4 + MAX_UPLOAD + MAX_METADATA, |db, body| {
        let invalid = || Error::new("invalid_upload", "Missing or incomplete log metadata.");
        let (prefix, rest) = body.split_first_chunk::<4>().ok_or_else(invalid)?;
        let size = u32::from_be_bytes(*prefix) as usize;
        if size > MAX_METADATA {
            return Err(invalid());
        }
        let (header, bytes) = rest.split_at_checked(size).ok_or_else(invalid)?;
        db.receive(parse(header)?, bytes)
    })
    .await
}

async fn push(State(app): State<App>, req: Request) -> Response {
    let cloud = app.cloud.clone();
    app.run(req, 0, move |db, _| {
        let remote = cloud.as_deref().ok_or_else(|| {
            Error::new(
                "not_configured",
                "Set the cloud address and token on this server first.",
            )
        })?;
        db.push(remote)
    })
    .await
}

impl App {
    // Neither the index nor a match download should hold a database connection.
    async fn scout_download<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = self
            .scout_pull
            .clone()
            .try_acquire_owned()
            .map_err(|_| busy())?;
        blocking(move || {
            let _permit = permit;
            work()
        })
        .await
    }

    // The permit and the connection stay together in the blocking task even
    // if the client disconnects. Only small query bodies can queue.
    async fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Reader) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = acquire(&self.slots).await?;
        let reader = self
            .readers
            .iter()
            .find_map(|r| r.clone().try_lock_owned().ok())
            .ok_or_else(busy)?;
        blocking(move || {
            let _permit = permit;
            let mut connection = reader;
            work(&mut connection)
        })
        .await
    }

    async fn write<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Store) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let mut db = self.db.clone().try_lock_owned().map_err(|_| busy())?;
        blocking(move || work(&mut db)).await
    }

    // Reserve the writer before buffering a potentially large upload.
    async fn run<T: Serialize + Send + 'static>(
        &self,
        req: Request,
        max: usize,
        work: impl FnOnce(&mut Store, &[u8]) -> Result<T> + Send + 'static,
    ) -> Response {
        let Ok(mut db) = self.db.clone().try_lock_owned() else {
            return reply::<()>(Err(busy()));
        };
        let bytes = match body(req, max).await {
            Ok(bytes) => bytes,
            Err(response) => return response,
        };
        reply(blocking(move || work(&mut db, &bytes)).await)
    }
}

async fn acquire(slots: &Arc<Semaphore>) -> Result<OwnedSemaphorePermit> {
    acquire_many(slots, 1).await
}

async fn acquire_many(slots: &Arc<Semaphore>, count: u32) -> Result<OwnedSemaphorePermit> {
    tokio::time::timeout(
        Duration::from_secs(5),
        slots.clone().acquire_many_owned(count),
    )
    .await
    .map_err(|_| busy())?
    .map_err(|_| busy())
}

fn busy() -> Error {
    Error::new(
        "busy",
        "Server busy. Try again when the current operation finishes.",
    )
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| Error::new("internal", "Operation failed. Check the server log."))?
}

async fn body(req: Request, max: usize) -> std::result::Result<axum::body::Bytes, Response> {
    match tokio::time::timeout(Duration::from_secs(90), to_bytes(req.into_body(), max)).await {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(_)) => Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("Could not read request. The limit is {max} bytes."),
        )
            .into_response()),
        Err(_) => {
            Err((StatusCode::REQUEST_TIMEOUT, "Upload timed out. Try again.").into_response())
        }
    }
}

fn reply<T: Serialize>(result: Result<T>) -> Response {
    match result {
        Ok(data) => Json(data).into_response(),
        Err(e) => {
            let status = match e.code.as_str() {
                "upload_too_large" => StatusCode::PAYLOAD_TOO_LARGE,
                "assignment_conflict" => StatusCode::CONFLICT,
                "not_found" => StatusCode::NOT_FOUND,
                "video_rate_limited" => StatusCode::TOO_MANY_REQUESTS,
                "video_network" => StatusCode::BAD_GATEWAY,
                "video_timeout" => StatusCode::GATEWAY_TIMEOUT,
                "video_download_failed" => StatusCode::FAILED_DEPENDENCY,
                // The request body was received. A 408 can make the browser
                // replay the entire POST after processing has rolled back.
                "timeout" => StatusCode::UNPROCESSABLE_ENTITY,
                "busy" => StatusCode::SERVICE_UNAVAILABLE,
                "io"
                | "disk_full"
                | "database"
                | "internal"
                | "decoder_unavailable"
                | "downloader_unavailable" => StatusCode::INTERNAL_SERVER_ERROR,
                _ => StatusCode::BAD_REQUEST,
            };
            (status, e.message).into_response()
        }
    }
}

#[cfg(test)]
#[path = "../tests/common/fixture.rs"]
mod fixture;
#[cfg(test)]
#[path = "../tests/common/match_fixture.rs"]
mod match_fixture;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod resource_tests {
    use super::*;

    #[test]
    fn team_listeners_require_suite_and_a_specific_private_address() {
        let mut options = Options::try_parse_from(["hawk-log-server", "--data", "unused"]).unwrap();
        assert_eq!(options.team_address().unwrap(), None);
        options.bind = Ipv4Addr::new(10, 88, 0, 2);
        assert!(options.team_address().is_err());
        let mut options = Options::try_parse_from([
            "hawk-log-server",
            "--data",
            "unused",
            "--bind",
            "10.88.0.2",
            "--public-url",
            "https://logs.example.org",
            "--suite-issuer",
            "https://apps.example.org/",
            "--suite-team",
            "T123",
            "--suite-public-key",
            "unused",
        ])
        .unwrap();
        assert_eq!(options.team_address().unwrap(), Some(options.bind));
        for ip in [Ipv4Addr::UNSPECIFIED, Ipv4Addr::new(203, 0, 113, 12)] {
            options.bind = ip;
            assert!(options.team_address().is_err());
        }
    }

    #[test]
    fn resource_flags_set_separate_engine_and_reader_limits() {
        let dir = tempfile::tempdir().unwrap();
        let opts = Options::try_parse_from([
            "hawk-log-server",
            "--data",
            dir.path().to_str().unwrap(),
            "--threads=2",
            "--memory-mib=128",
            "--spill-mib=64",
            "--query-slots=3",
            "--quack-connections=8",
        ])
        .unwrap();
        assert_eq!(
            opts.database(),
            DatabaseOptions {
                threads: 2,
                memory_mib: 128,
                spill_mib: 64,
            }
        );
        assert_eq!(opts.quack_connections, 8);
        let db = Store::open_with_options(&opts.data, opts.database()).unwrap();
        let auth = auth::Auth::local(dir.path(), "local-test-token").unwrap();
        let app = App::with_query_slots(db, auth, None, opts.query_slots).unwrap();
        assert_eq!(app.readers.len(), 3);
        assert_eq!(app.slots.available_permits(), 3);
    }

    #[test]
    fn reject_invalid_resource_limits_before_starting() {
        for arg in [
            "--threads=0",
            "--threads=1025",
            "--memory-mib=0",
            "--memory-mib=1GB",
            "--spill-mib=0",
            "--query-slots=0",
            "--query-slots=256",
            "--quack-connections=0",
            "--quack-connections=1025",
        ] {
            assert!(
                Options::try_parse_from(["server", "--data", ".", arg]).is_err(),
                "{arg}"
            );
        }
    }
}
