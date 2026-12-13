//! Client for a shared library served by `hawk-scope serve`. Tokens come from
//! `HAWK_SCOPE_TOKEN` or this computer's keychain, keyed by the server address.
use crate::core::{
    Control, Error, Library, Result,
    sync::{ChangeSet, Operation, OperationOutcome, OperationStatus, PullOutcome},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{io::Write, path::Path, time::Duration};

/// Largest JSON response accepted, matching the largest query result.
const MAX_JSON_BYTES: u64 = 80 << 20;
/// Keychain service under which tokens are saved, one entry per server address.
const KEYCHAIN_SERVICE: &str = "hawk-scope";

pub struct Remote {
    agent: ureq::Agent,
    base: String,
    authorization: String,
    progress: Option<Box<dyn Fn(SyncPhase) + Send + Sync>>,
}

/// Where a push or pull is, with actual counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncPhase {
    Sending { done: usize, total: usize },
    Downloading { done: usize, total: usize },
    Applying,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PushOutcome {
    pub applied: usize,
    pub conflicts: usize,
    pub rejected: usize,
}
#[derive(Debug, Clone, Serialize)]
pub struct SyncOutcome {
    pub push: PushOutcome,
    pub pull: PullOutcome,
}

#[derive(Deserialize)]
struct Envelope {
    ok: bool,
    data: Option<Value>,
    error: Option<Error>,
}
#[derive(Deserialize)]
struct PushResult {
    operation_id: String,
    #[serde(flatten)]
    outcome: OperationOutcome,
}
#[derive(Deserialize)]
struct PushResponse {
    results: Vec<PushResult>,
    stopped: Option<Error>,
}
#[derive(Deserialize)]
struct Changes {
    change_id: String,
    change_set: ChangeSet,
}

fn unreachable(error: impl std::fmt::Display) -> Error {
    Error::new(
        "offline",
        format!("Can't reach the shared library: {error}. Check the address and your connection"),
    )
}

/// Check a shared library address and return it without a trailing slash. HTTPS is
/// required, except for a server on this computer.
pub fn address(base: &str) -> Result<String> {
    let base = base.trim().trim_end_matches('/');
    let invalid = || {
        Error::new(
            "invalid_arguments",
            "Give the shared library's address without a path, such as https://scope.example.org",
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

fn keychain(error: keyring::Error) -> Error {
    Error::new(
        "keychain_unavailable",
        format!("Can't use this computer's keychain: {error}. Set HAWK_SCOPE_TOKEN instead"),
    )
}

/// Save a token for the shared library at `base` in this computer's keychain.
pub fn save_token(base: &str, token: &str) -> Result<()> {
    keyring::Entry::new(KEYCHAIN_SERVICE, &address(base)?)
        .and_then(|entry| entry.set_password(token))
        .map_err(keychain)
}

/// Remove the saved token for `base`. Returns false when none was saved.
pub fn forget_token(base: &str) -> Result<bool> {
    match keyring::Entry::new(KEYCHAIN_SERVICE, &address(base)?)
        .and_then(|entry| entry.delete_credential())
    {
        Ok(()) => Ok(true),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(error) => Err(keychain(error)),
    }
}

fn saved_token(base: &str) -> Result<Option<String>> {
    match keyring::Entry::new(KEYCHAIN_SERVICE, base).and_then(|entry| entry.get_password()) {
        Ok(token) => Ok(Some(token)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(keychain(error)),
    }
}

impl Remote {
    /// `base` is the server address, such as `https://scope.example.org`.
    pub fn new(base: &str, token: &str) -> Result<Self> {
        let base = address(base)?;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .build()
            .into();
        Ok(Self {
            agent,
            base,
            authorization: format!("Bearer {token}"),
            progress: None,
        })
    }

    /// Report each step of later pushes and pulls to `report`.
    pub fn with_progress(mut self, report: impl Fn(SyncPhase) + Send + Sync + 'static) -> Self {
        self.progress = Some(Box::new(report));
        self
    }

    fn report(&self, phase: SyncPhase) {
        if let Some(report) = &self.progress {
            report(phase);
        }
    }

    /// Connect with `HAWK_SCOPE_TOKEN`, or else the token saved by `sign-in`.
    pub fn signed_in(base: &str) -> Result<Self> {
        let base = address(base)?;
        let token = match std::env::var("HAWK_SCOPE_TOKEN") {
            Ok(token) if !token.trim().is_empty() => token,
            _ => saved_token(&base)?.ok_or_else(|| {
                Error::new(
                    "signed_out",
                    format!("Sign in to {base} first: hawk-scope sign-in --remote {base}"),
                )
            })?,
        };
        Self::new(&base, token.trim())
    }

    /// Connect to the shared library this copy syncs with.
    pub fn for_copy(library: &Library, c: &Control) -> Result<Self> {
        let base = library.sync_status(c)?.remote.ok_or_else(|| {
            Error::new(
                "not_a_copy",
                "This library isn't a copy of a shared library. Use sync join to make one",
            )
        })?;
        Self::signed_in(&base)
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn read<T: DeserializeOwned>(mut response: ureq::http::Response<ureq::Body>) -> Result<T> {
        let envelope: Envelope = response
            .body_mut()
            .with_config()
            .limit(MAX_JSON_BYTES)
            .read_json()
            .map_err(|e| Error::new("invalid_response", e))?;
        match (envelope.ok, envelope.data, envelope.error) {
            (true, Some(data), _) => {
                serde_json::from_value(data).map_err(|e| Error::new("invalid_response", e))
            }
            (false, _, Some(error)) => Err(error),
            _ => Err(Error::new("invalid_response", "Unexpected server response")),
        }
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let response = self
            .agent
            .get(self.url(path))
            .header("Authorization", &self.authorization)
            .call()
            .map_err(unreachable)?;
        Self::read(response)
    }

    fn post<T: DeserializeOwned>(&self, path: &str, body: &impl Serialize) -> Result<T> {
        let response = self
            .agent
            .post(self.url(path))
            .header("Authorization", &self.authorization)
            .send_json(body)
            .map_err(unreachable)?;
        Self::read(response)
    }

    /// The shared library's sync status, including its identity.
    pub fn status(&self) -> Result<crate::core::sync::SyncStatus> {
        self.get("/v1/status")
    }

    /// Make an empty folder into a copy of the shared library and pull everything.
    pub fn create_copy(&self, library: &Library, c: &Control) -> Result<PullOutcome> {
        let status = self.status()?;
        library.initialize_replica(&status.library_id, &self.base, c)?;
        self.pull(library, c)
    }

    /// Make an existing library into a copy of the shared library, then sync. With
    /// `send`, its logs and edits are sent, which needs an empty shared library;
    /// without it, they are deleted and the copy takes the shared library's data.
    /// The shared library itself is never cleared.
    pub fn link(&self, library: &Library, send: bool, c: &Control) -> Result<SyncOutcome> {
        let shared = self.status()?;
        if shared.copy {
            return Err(Error::new(
                "invalid_arguments",
                "That address serves a copy, not a shared library",
            ));
        }
        if send && shared.edits > 0 && library.sync_status(c)?.edits > 0 {
            return Err(Error::new(
                "shared_library_not_empty",
                "The shared library already has data, so this library's logs and edits can't be sent to it. To link anyway, delete this library's data as part of linking",
            ));
        }
        library.link_replica(&shared.library_id, &self.base, send, c)?;
        self.sync(library, c)
    }

    /// Push this copy's edits in order, uploading each imported log first.
    pub fn push(&self, library: &Library, c: &Control) -> Result<PushOutcome> {
        let mut outcome = PushOutcome::default();
        let pending = library.pending_operations(c)?;
        let total = pending.len();
        for (done, pending) in pending.into_iter().enumerate() {
            c.check()?;
            self.report(SyncPhase::Sending { done, total });
            if let (Operation::Import(import), Some(original)) =
                (&pending.operation, &pending.original)
            {
                let file = std::fs::File::open(original)?;
                let response = self
                    .agent
                    .put(self.url(&format!("/v1/originals/{}", import.sha256)))
                    .header("Authorization", &self.authorization)
                    .send(file)
                    .map_err(unreachable)?;
                Self::read::<Value>(response)?;
            }
            let response: PushResponse = self.post(
                "/v1/operations",
                &json!({"operations":[{"operation_id": pending.operation_id, "operation": pending.operation}]}),
            )?;
            if let Some(error) = response.stopped {
                return Err(error);
            }
            let Some(result) = response
                .results
                .into_iter()
                .find(|r| r.operation_id == pending.operation_id)
            else {
                return Err(Error::new("invalid_response", "The server skipped an edit"));
            };
            library.mark_operation(&pending.operation_id, &result.outcome, c)?;
            match result.outcome.status {
                OperationStatus::Applied => outcome.applied += 1,
                OperationStatus::Conflict => outcome.conflicts += 1,
                OperationStatus::Rejected => outcome.rejected += 1,
            }
        }
        Ok(outcome)
    }

    /// Download the changes since this copy's last pull and apply them.
    pub fn pull(&self, library: &Library, c: &Control) -> Result<PullOutcome> {
        let cursor = library.sync_status(c)?.cursor;
        let path = match cursor {
            Some(cursor) => format!("/v1/changes?after={cursor}"),
            None => "/v1/changes".to_owned(),
        };
        let changes: Changes = self.get(&path)?;
        let directory = tempfile::tempdir()?;
        for name in ["catalog", "telemetry", "originals"] {
            std::fs::create_dir(directory.path().join(name))?;
        }
        let mut files = Vec::new();
        for table in &changes.change_set.tables {
            for (kind, rows) in [("inserted", table.inserted), ("deleted", table.deleted)] {
                if rows > 0 {
                    files.push(format!("catalog/{}.{kind}.parquet", table.name));
                }
            }
        }
        for source in &changes.change_set.sources {
            files.push(format!("telemetry/{}.parquet", source.source_id));
            let original = Path::new(&source.original)
                .file_name()
                .ok_or_else(|| Error::new("invalid_response", "Invalid original path"))?;
            let original = format!("originals/{}", original.to_string_lossy());
            // A copy keeps originals it already has.
            if !library.root.join(&original).is_file() {
                files.push(original);
            }
        }
        let total = files.len();
        for (done, file) in files.iter().enumerate() {
            c.check()?;
            self.report(SyncPhase::Downloading { done, total });
            self.download(&changes.change_id, file, &directory.path().join(file))?;
        }
        self.report(SyncPhase::Applying);
        std::fs::write(
            directory.path().join("manifest.json"),
            serde_json::to_vec(&changes.change_set).map_err(|e| Error::new("serialization", e))?,
        )?;
        library.apply_changes(directory.path(), c)
    }

    fn download(&self, change: &str, file: &str, target: &Path) -> Result<()> {
        let mut response = self
            .agent
            .get(self.url(&format!("/v1/changes/{change}/{file}")))
            .header("Authorization", &self.authorization)
            .call()
            .map_err(unreachable)?;
        if !response.status().is_success() {
            return Self::read::<Value>(response).map(drop);
        }
        let mut output = std::fs::File::create(target)?;
        std::io::copy(&mut response.body_mut().as_reader(), &mut output).map_err(unreachable)?;
        output.flush()?;
        Ok(())
    }

    /// Push, then pull.
    pub fn sync(&self, library: &Library, c: &Control) -> Result<SyncOutcome> {
        let push = self.push(library, c)?;
        let pull = self.pull(library, c)?;
        Ok(SyncOutcome { push, pull })
    }
}

#[cfg(test)]
mod tests {
    use super::address;

    #[test]
    fn addresses_need_https_except_on_this_computer() {
        for (given, expected) in [
            ("https://scope.example.org/", "https://scope.example.org"),
            (
                "https://scope.example.org:8443",
                "https://scope.example.org:8443",
            ),
            ("http://127.0.0.1:8750", "http://127.0.0.1:8750"),
            ("http://localhost:8750", "http://localhost:8750"),
            ("http://[::1]:8750", "http://[::1]:8750"),
        ] {
            assert_eq!(address(given).unwrap(), expected);
        }
        for refused in [
            "http://scope.example.org",
            "http://127.0.0.1.example.org",
            "https://scope.example.org/v1",
            "https://user@scope.example.org",
            "ftp://scope.example.org",
            "scope.example.org",
            "https://",
        ] {
            assert_eq!(
                address(refused).unwrap_err().code,
                "invalid_arguments",
                "{refused}"
            );
        }
    }
}
