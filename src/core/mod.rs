use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
pub mod access;
pub mod feedback;
pub mod query;
pub mod store;
pub type Result<T> = std::result::Result<T, Error>;
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct Error {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}
impl Error {
    pub fn new(code: &str, message: impl ToString) -> Self {
        Self {
            code: code.into(),
            message: message.to_string(),
            details: None,
        }
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::new(
            if e.kind() == std::io::ErrorKind::StorageFull {
                "disk_full"
            } else {
                "io"
            },
            e,
        )
    }
}
impl From<duckdb::Error> for Error {
    fn from(e: duckdb::Error) -> Self {
        let message = e.to_string();
        let lower = message.to_ascii_lowercase();
        let disk_full = [
            "no space left on device",
            "database or disk is full",
            "disk full",
            "not enough space on the disk",
        ]
        .iter()
        .any(|needle| lower.contains(needle));
        Self::new(if disk_full { "disk_full" } else { "database" }, message)
    }
}
impl From<wpilog_polars::error::WpilogError> for Error {
    fn from(e: wpilog_polars::error::WpilogError) -> Self {
        Self::new("decode", e)
    }
}
#[derive(Clone, Copy)]
pub struct Control {
    deadline: Instant,
}

impl Default for Control {
    fn default() -> Self {
        Self::new(Duration::from_secs(120))
    }
}
impl Control {
    pub fn new(timeout: Duration) -> Self {
        Self {
            deadline: Instant::now() + timeout,
        }
    }
    pub fn check(&self) -> Result<()> {
        if Instant::now() >= self.deadline {
            Err(Error::new("timeout", "Operation deadline exceeded"))
        } else {
            Ok(())
        }
    }
}
/// Owns the interrupt worker so every return (including errors) stops and joins it.
pub(crate) struct InterruptGuard {
    done: std::sync::mpsc::Sender<()>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl InterruptGuard {
    pub(crate) fn start(conn: &duckdb::Connection, control: &Control) -> Result<Self> {
        control.check()?;
        let interrupt = conn.interrupt_handle();
        let remaining = control.deadline.saturating_duration_since(Instant::now());
        let (done, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                receiver.recv_timeout(remaining)
            {
                interrupt.interrupt();
            }
        });
        Ok(Self {
            done,
            worker: Some(worker),
        })
    }
}
impl Drop for InterruptGuard {
    fn drop(&mut self) {
        let _ = self.done.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
pub(crate) fn id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
/// A stable identity derived from length-delimited parts, so every library that
/// sees the same content assigns the same ID.
pub(crate) fn derived_id(parts: &[&str]) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    format!("{:x}", hash.finalize())[..32].to_owned()
}
pub(crate) fn literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}
pub(crate) fn path_sql(p: &Path) -> String {
    literal(&p.to_string_lossy().replace('\\', "/"))
}
impl From<hoot_polars::HootError> for Error {
    fn from(e: hoot_polars::HootError) -> Self {
        Self::new("decode", e)
    }
}
pub const DATABASE_FILE: &str = "logs.duckdb";
/// The commit a release build came from.
pub const REVISION: &str = match option_env!("HAWK_LOG_REVISION") {
    Some(revision) => revision,
    None => "unknown",
};

/// Reject backup and unrelated library directories before creating any files.
fn check_data_directory(root: &Path) -> Result<()> {
    for marker in ["catalog.sqlite", "lake.duckdb", "manifest.json"] {
        if root.join(marker).try_exists()? {
            return Err(Error::new(
                "invalid_directory",
                "Choose a new log server directory. Keep the existing library or backup intact.",
            ));
        }
    }
    // Don't silently start an empty library alongside an existing database.
    if root.is_dir() && !root.join(DATABASE_FILE).try_exists()? {
        for entry in std::fs::read_dir(root)? {
            let file = entry?.path();
            if file
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("duckdb"))
            {
                return Err(Error::new(
                    "invalid_directory",
                    format!(
                        "Found a different database at {}. Choose an empty directory or a library containing {DATABASE_FILE}.",
                        file.display()
                    ),
                ));
            }
        }
    }
    Ok(())
}

pub fn address(base: &str) -> Result<String> {
    let base = base.trim().trim_end_matches('/');
    let invalid = || {
        Error::new(
            "invalid_arguments",
            "Give the server's address without a path, such as https://logs.example.org",
        )
    };
    let (host, secure) = match (base.strip_prefix("https://"), base.strip_prefix("http://")) {
        (Some(host), _) => (host, true),
        (_, Some(host)) => (host, false),
        _ => return Err(invalid()),
    };
    if host.is_empty() || host.contains(['/', '?', '#', '@', ' ']) {
        return Err(invalid());
    }
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    if !secure && !matches!(name, "localhost" | "127.0.0.1" | "::1") {
        return Err(Error::new(
            "invalid_arguments",
            "Use an https address; plain http works only for a server on this computer",
        ));
    }
    Ok(base.to_owned())
}
