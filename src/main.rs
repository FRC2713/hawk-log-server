mod auth;
mod core;
mod mcp;

use crate::core::{
    Error, Result,
    store::{
        Entry, MAX_METADATA, MAX_UPLOAD, Metadata, QuackOptions, Reader, Recording, Remote, Store,
        Upload, UploadStatus,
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
use clap::Parser;
use serde::{Deserialize, Serialize};
use std::{
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, Semaphore};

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
    /// Listen on a team interface only with Suite sign-in configured.
    #[arg(long, default_value_t = Ipv4Addr::LOCALHOST)]
    bind: Ipv4Addr,
    #[arg(long, default_value_t = 8787)]
    port: u16,
    #[command(flatten)]
    auth: auth::Options,
    /// Also accept read-only DuckDB clients on this loopback port.
    #[arg(long, env = "HAWK_QUACK_PORT")]
    quack_port: Option<u16>,
    /// Directory containing signed httpfs and quack extensions for DuckDB 2.0.0.
    #[arg(long, requires = "quack_port", env = "HAWK_QUACK_EXTENSIONS")]
    quack_extensions: Option<PathBuf>,
    /// Destination for a manual push. Set HAWK_CLOUD_TOKEN separately.
    #[arg(long, env = "HAWK_CLOUD_URL")]
    cloud: Option<String>,
    /// Write originals and a metadata manifest to a new directory, then exit.
    #[arg(long, conflicts_with = "restore_from")]
    backup_to: Option<PathBuf>,
    /// Rebuild a new data directory from an existing backup, then exit.
    #[arg(long)]
    restore_from: Option<PathBuf>,
}

#[derive(Clone)]
struct App {
    db: Arc<Mutex<Store>>,
    readers: Arc<[Arc<Mutex<Reader>>]>,
    slots: Arc<Semaphore>,
    cloud: Option<Arc<Remote>>,
    auth: auth::Auth,
}

impl App {
    fn new(db: Store, auth: auth::Auth, cloud: Option<Remote>) -> Result<Self> {
        const SLOTS: usize = 4;
        let readers = (0..SLOTS)
            .map(|_| db.reader().map(|r| Arc::new(Mutex::new(r))))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            readers: readers.into(),
            slots: Arc::new(Semaphore::new(SLOTS)),
            db: Arc::new(Mutex::new(db)),
            auth,
            cloud: cloud.map(Arc::new),
        })
    }

    fn router(self) -> Router {
        let auth = self.auth.clone();
        let api = Router::new()
            .merge(mcp::router())
            .route("/align", post(align))
            .route("/logs", post(upload))
            .route("/query", post(query))
            .route("/build-query", post(build_query))
            .route("/catalog", post(catalog))
            .route("/metadata", post(edit))
            .route("/reprocess", post(reprocess))
            .route("/manifest", post(manifest))
            .route("/receive", post(receive))
            .route("/push", post(push))
            .with_state(self);
        let mode = if auth.has_local_browser() {
            "local"
        } else if auth.has_suite() {
            "team"
        } else {
            "bearer"
        };
        let page = include_str!("web/index.html").replace("{{mode}}", mode);
        let script = include_str!("web/logs.js").replace(
            "<!--aligned-samples-->",
            include_str!("web/aligned_samples.sql").trim(),
        );
        auth.protect(api)
            .route("/console.css", get(async || asset("text/css", include_str!("web/console.css"))))
            .route("/console.js", get(async || asset("text/javascript", include_str!("web/console.js"))))
            .route("/preview.mjs", get(async || asset("text/javascript", include_str!("web/preview.mjs"))))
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
    if options.auth.handle_command(&options.data)? {
        return Ok(());
    }
    if let Some(from) = options.restore_from {
        println!("Restored {} logs.", Store::restore(&from, &options.data)?);
        return Ok(());
    }
    if let Some(to) = options.backup_to {
        if !options.data.join("scope.duckdb").is_file() {
            return Err("No server database in the selected directory.".into());
        }
        println!(
            "Backed up {} logs.",
            Store::open(&options.data)?.backup(&to)?
        );
        return Ok(());
    }
    let cloud = options
        .cloud
        .as_deref()
        .map(|url| Remote::new(url, &std::env::var("HAWK_CLOUD_TOKEN").unwrap_or_default()))
        .transpose()?;
    if !options.bind.is_loopback() && !options.auth.has_suite_config() {
        return Err("Configure Suite sign-in before listening outside loopback.".into());
    }
    let listener = tokio::net::TcpListener::bind((options.bind, options.port)).await?;
    let auth = options
        .auth
        .open(&options.data, listener.local_addr()?.port())?;
    if auth.has_local_browser() {
        eprintln!("Local browser access enabled. Do not proxy this listener.");
    }
    let (db, _quack) = if let Some(port) = options.quack_port {
        let (store, server) = Store::open_with_quack(
            &options.data,
            QuackOptions {
                port,
                extensions: options.quack_extensions,
                auth: auth.clone(),
            },
        )?;
        eprintln!("DuckDB quack:localhost:{port} (read-only)");
        (store, Some(server))
    } else {
        (Store::open(&options.data)?, None)
    };
    let app = App::new(db, auth, cloud)?;
    println!("Hawk log server http://{}", listener.local_addr()?);
    axum::serve(
        listener,
        app.router()
            .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown())
    .await?;
    Ok(())
}
async fn shutdown() {
    #[cfg(windows)]
    if let Ok(mut stop) = tokio::signal::windows::ctrl_break() {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => (),
            _ = stop.recv() => (),
        }
        return;
    }
    #[cfg(unix)]
    if let Ok(mut stop) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => (),
            _ = stop.recv() => (),
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

async fn upload(State(app): State<App>, Query(info): Query<Upload>, req: Request) -> Response {
    app.run(req, MAX_UPLOAD, move |db, bytes| db.upload(info, bytes))
        .await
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

#[derive(Serialize)]
struct Catalog {
    recordings: std::collections::HashMap<String, Recording>,
    entries: Vec<Entry>,
    uploads: Vec<UploadStatus>,
    cloud: Option<String>,
}

async fn catalog(State(app): State<App>, req: Request) -> Response {
    let cloud = app.cloud.clone();
    app.run(req, 0, move |db, _| {
        let entries = db.entries()?;
        let uploads = match cloud.as_deref() {
            Some(remote) => db.current_statuses(remote, &entries)?,
            None => Vec::new(),
        };
        Ok(Catalog {
            recordings: db.recordings()?,
            entries,
            uploads,
            cloud: cloud.map(|remote| remote.url().to_owned()),
        })
    })
    .await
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
        db.reprocess(&parse::<Reprocess>(bytes)?.sha256)
    })
    .await
}

async fn edit(State(app): State<App>, req: Request) -> Response {
    app.run(req, MAX_METADATA, |db, bytes| {
        let Edit { entry, expected } = parse(bytes)?;
        db.edit(entry, &expected)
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
    // The permit and the connection stay together in the blocking task even
    // if the client disconnects. Only small query bodies can queue.
    async fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Reader) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit =
            tokio::time::timeout(Duration::from_secs(5), self.slots.clone().acquire_owned())
                .await
                .map_err(|_| busy())?
                .map_err(|_| busy())?;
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
                "assignment_conflict" => StatusCode::CONFLICT,
                "not_found" => StatusCode::NOT_FOUND,
                // The request body was received. A 408 can make the browser
                // replay the entire POST after processing has rolled back.
                "timeout" => StatusCode::UNPROCESSABLE_ENTITY,
                "busy" => StatusCode::SERVICE_UNAVAILABLE,
                "io" | "disk_full" | "database" | "internal" => StatusCode::INTERNAL_SERVER_ERROR,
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
mod tests;
