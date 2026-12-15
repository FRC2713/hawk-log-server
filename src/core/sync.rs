//! Shared libraries: replayable edit operations and server change sets.
//!
//! Every edit records an [`Operation`] in the same transaction as its effects.
//! A replica pushes its pending operations to the server, which replays them
//! with the same identities. The server then exports a [`ChangeSet`]: net
//! catalog row changes from DuckLake's change feed, plus telemetry and the
//! originals for newly cataloged files. Before applying it, a replica
//! rewinds its own unconfirmed edits with DuckLake time travel, so its shared
//! tables always equal the server's at the pulled cursor.
use super::*;
mod merge;
use duckdb::{Connection, OptionalExt, params};
use merge::MergeCatalog;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use storage::Original;

pub(crate) const SCHEMA: &str = "CREATE TABLE catalog.operations (sequence BIGINT, operation_id VARCHAR, kind VARCHAR, request_json VARCHAR, status VARCHAR, outcome_json VARCHAR); CREATE TABLE catalog.sync_state (role VARCHAR, remote_library VARCHAR, remote_url VARCHAR, cursor BIGINT);";

/// Catalog tables that belong to one library and are never exchanged.
/// Publication bookkeeping is rebuilt from the shared tables after a pull.
const LOCAL_TABLES: &[&str] = &[
    "library",
    "storage_layout",
    "history",
    "history_operations",
    "operations",
    "sync_state",
    "discovery_publication",
    "raw_publications",
    "published_columns",
];

/// Version of the change set directory layout.
const CHANGE_SET_FORMAT: u32 = 2;

/// An edit that the server can replay with the identities chosen where it was made.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    CreateRobot {
        robot_id: String,
        name: String,
        season: i32,
        team: Option<i32>,
    },
    Import(ImportOperation),
    UpdatePractice {
        robot_id: String,
        session_id: String,
        name: String,
        tags: Vec<String>,
        previous_name: String,
        previous_tags: Vec<String>,
    },
    SaveSignal {
        robot_id: String,
        signal_id: String,
        expected_revision: Option<i64>,
        input: mappings::SignalInput,
    },
    RemoveSignal {
        robot_id: String,
        signal_id: String,
        expected_revision: i64,
    },
    SetQueryName {
        name_kind: String,
        entity_id: String,
        expected_revision: i64,
        name: String,
    },
    EstablishAlignment {
        session_id: String,
        reference: Option<String>,
        previous_reference: Option<String>,
    },
    ApplyAlignmentCandidate {
        candidate_json: String,
    },
    SaveKnowledge(knowledge::SaveRequest),
}
impl Operation {
    fn kind(&self) -> &'static str {
        match self {
            Self::CreateRobot { .. } => "create_robot",
            Self::Import(_) => "import",
            Self::UpdatePractice { .. } => "update_practice",
            Self::SaveSignal { .. } => "save_signal",
            Self::RemoveSignal { .. } => "remove_signal",
            Self::SetQueryName { .. } => "set_query_name",
            Self::EstablishAlignment { .. } => "establish_alignment",
            Self::ApplyAlignmentCandidate { .. } => "apply_alignment_candidate",
            Self::SaveKnowledge(_) => "save_knowledge",
        }
    }

    /// What the edit did, in words a person recognizes.
    pub fn describe(&self) -> String {
        match self {
            Self::CreateRobot { name, .. } => format!("Create robot {name}"),
            Self::Import(import) => {
                let file = import
                    .original_path
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(&import.original_path);
                format!("Import {file}")
            }
            Self::UpdatePractice {
                name,
                previous_name,
                ..
            } if name != previous_name => format!("Rename practice {previous_name} to {name}"),
            Self::UpdatePractice { name, .. } => format!("Change tags of practice {name}"),
            Self::SaveSignal { input, .. } => format!("Save signal {}", input.name),
            Self::RemoveSignal { .. } => "Remove a signal".into(),
            Self::SetQueryName { name, .. } => format!("Rename a query name to {name}"),
            Self::EstablishAlignment { .. } => "Change a session's alignment".into(),
            Self::ApplyAlignmentCandidate { .. } => "Apply an alignment".into(),
            Self::SaveKnowledge(request) => format!("Save note {}", request.note.title),
        }
    }
}

/// The resolved placement of one imported log. Provenance paths are text from
/// the machine that imported it and are never opened by the server.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ImportOperation {
    pub robot_id: String,
    pub source_id: String,
    pub sha256: String,
    pub byte_length: i64,
    pub format: String,
    pub session_id: String,
    pub recording_id: String,
    /// Present when the import created the session with this label.
    pub session_label: Option<String>,
    pub original_path: String,
    pub run_directory: Option<String>,
    pub relative_path: String,
    pub allow_additional_robot: bool,
}

/// Who an edit belongs to. Local edits get a fresh identity; replayed edits keep theirs.
#[derive(Debug, Clone)]
pub(crate) struct Origin {
    pub operation_id: String,
    pub remote: bool,
}
impl Origin {
    pub(crate) fn local() -> Self {
        Self {
            operation_id: id(),
            remote: false,
        }
    }
    fn remote(operation_id: &str) -> Self {
        Self {
            operation_id: operation_id.into(),
            remote: true,
        }
    }
}

/// Record an operation inside the caller's open transaction.
pub(crate) fn record(conn: &Connection, origin: &Origin, operation: &Operation) -> Result<()> {
    let status = if origin.remote {
        "applied"
    } else if role(conn)?.is_some() {
        "pending"
    } else {
        "local"
    };
    conn.execute(
        "INSERT INTO catalog.operations SELECT coalesce(max(sequence),0)+1,?,?,?,?,NULL FROM catalog.operations",
        params![
            origin.operation_id,
            operation.kind(),
            json(operation)?,
            status
        ],
    )?;
    Ok(())
}

fn json<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| Error::new("serialization", e))
}

#[derive(Debug)]
struct SyncState {
    remote_library: String,
    remote_url: String,
    cursor: Option<i64>,
}
fn role(conn: &Connection) -> Result<Option<SyncState>> {
    Ok(conn
        .query_row(
            "SELECT remote_library,remote_url,cursor FROM catalog.sync_state WHERE role='replica'",
            [],
            |r| {
                Ok(SyncState {
                    remote_library: r.get(0)?,
                    remote_url: r.get(1)?,
                    cursor: r.get(2)?,
                })
            },
        )
        .optional()?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationStatus {
    Applied,
    Conflict,
    Rejected,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationOutcome {
    pub status: OperationStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Error>,
}

/// An edit the shared library didn't apply, kept until someone dismisses it.
#[derive(Debug, Clone, Serialize)]
pub struct SyncProblem {
    pub operation_id: String,
    /// What the edit did, in words.
    pub edit: String,
    pub status: OperationStatus,
    pub error: Option<Error>,
}

/// A replica edit waiting to be pushed, with the retained original an import needs.
#[derive(Debug, Clone, Serialize)]
pub struct PendingOperation {
    pub sequence: i64,
    pub operation_id: String,
    pub operation: Operation,
    pub original: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TableChange {
    pub name: String,
    pub deleted: u64,
    pub inserted: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceChange {
    pub source_id: String,
    pub robot_id: String,
    pub rows: u64,
}

/// A directory with `manifest.json`, `catalog/*.parquet`, `telemetry/*.parquet` and `originals/*`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeSet {
    pub format: u32,
    pub library_id: String,
    pub schema_version: i64,
    pub after: Option<i64>,
    pub cursor: i64,
    pub tables: Vec<TableChange>,
    pub sources: Vec<SourceChange>,
    pub originals: Vec<Original>,
    pub removed_sources: Vec<String>,
}
#[derive(Debug, Clone, Serialize)]
pub struct PullOutcome {
    pub cursor: i64,
    pub rewound_tables: usize,
    pub changed_tables: usize,
    pub sources: usize,
}

/// Classify a replay failure: conflicts need a person, rejections never apply,
/// and anything else is transient and returned as an error for a later retry.
fn classify(error: Error) -> Result<OperationOutcome> {
    let status = match error.code.as_str() {
        "stale_revision"
        | "stale_candidate"
        | "missing_entity"
        | "ambiguous_name"
        | "ownership_mismatch"
        | "invalid_destination"
        | "required_choice"
        | "conflict"
        | "operation_reused"
        | "protected_session"
        | "invalid_reference" => OperationStatus::Conflict,
        "cancelled" | "timeout" | "io" | "database" | "disk_full" | "indeterminate"
        | "commit_uncertain" | "commit_failed" | "publication_failed" => return Err(error),
        _ => OperationStatus::Rejected,
    };
    Ok(OperationOutcome {
        status,
        error: Some(error),
    })
}

fn shared_tables(conn: &Connection) -> Result<Vec<(String, Vec<String>)>> {
    let mut statement = conn.prepare("SELECT table_name, list(column_name ORDER BY column_index) FROM duckdb_columns() WHERE database_name='lake' AND schema_name='catalog' GROUP BY table_name ORDER BY table_name")?;
    let tables = statement
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, duckdb::types::Value>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    tables
        .into_iter()
        .filter(|(name, _)| !LOCAL_TABLES.contains(&name.as_str()))
        .map(|(name, columns)| {
            let duckdb::types::Value::List(columns) = columns else {
                return Err(Error::new("invalid_catalog", "Unexpected column listing"));
            };
            let columns = columns
                .into_iter()
                .map(|c| match c {
                    duckdb::types::Value::Text(c) => Ok(c),
                    _ => Err(Error::new("invalid_catalog", "Unexpected column name")),
                })
                .collect::<Result<_>>()?;
            Ok((name, columns))
        })
        .collect()
}

fn column_list(columns: &[String]) -> String {
    columns
        .iter()
        .map(|c| names::quote_identifier(c))
        .collect::<Vec<_>>()
        .join(",")
}

/// Net row changes of one catalog table between two snapshots, as two SELECTs.
fn net_changes(table: &str, columns: &str, from: i64, to: i64) -> (String, String) {
    let changes = format!(
        "ducklake_table_changes('lake','catalog',{},{},{})",
        literal(table),
        from + 1,
        to
    );
    let added = format!(
        "SELECT {columns} FROM {changes} WHERE change_type IN ('insert','update_postimage')"
    );
    let removed = format!(
        "SELECT {columns} FROM {changes} WHERE change_type IN ('delete','update_preimage')"
    );
    (
        format!("{added} EXCEPT ALL {removed}"),
        format!("{removed} EXCEPT ALL {added}"),
    )
}

fn head(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT max(snapshot_id) FROM ducklake_snapshots('lake')",
        [],
        |r| r.get(0),
    )?)
}

/// Replace a multiset of rows: remove exactly the rows in `deleted`, then add `inserted`.
/// Fails when a removed row is missing, because the tables have then diverged.
fn apply_delta(
    conn: &Connection,
    table: &str,
    columns: &[String],
    deleted: &str,
    inserted: &str,
) -> Result<()> {
    let list = column_list(columns);
    let matches = columns
        .iter()
        .map(|c| {
            let c = names::quote_identifier(c);
            format!("t.{c} IS NOT DISTINCT FROM d.{c}")
        })
        .collect::<Vec<_>>()
        .join(" AND ");
    let target = format!("catalog.{}", names::quote_identifier(table));
    let exists = format!("EXISTS (SELECT 1 FROM ({deleted}) d WHERE {matches})");
    conn.execute_batch(&format!(
        "CREATE OR REPLACE TEMP TABLE hawk_sync_matched AS SELECT {list} FROM {target} t WHERE {exists};
         CREATE OR REPLACE TEMP TABLE hawk_sync_kept AS SELECT * FROM hawk_sync_matched EXCEPT ALL SELECT {list} FROM ({deleted});"
    ))?;
    let (matched, kept, removed): (i64, i64, i64) = conn.query_row(
        &format!("SELECT (SELECT count(*) FROM hawk_sync_matched),(SELECT count(*) FROM hawk_sync_kept),(SELECT count(*) FROM ({deleted}))"),
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if matched - kept != removed {
        return Err(Error::new(
            "replica_diverged",
            format!(
                "This copy no longer matches the shared library ({table}). Create a new copy and sync again"
            ),
        ));
    }
    if removed > 0 {
        conn.execute_batch(&format!(
            "DELETE FROM {target} t WHERE {exists}; INSERT INTO {target} ({list}) SELECT {list} FROM hawk_sync_kept;"
        ))?;
    }
    conn.execute_batch(&format!(
        "INSERT INTO {target} ({list}) SELECT {list} FROM ({inserted});"
    ))?;
    Ok(())
}

fn telemetry_table(robot: &str) -> String {
    format!(
        "telemetry.{}",
        names::quote_identifier(&format!("robot_{robot}"))
    )
}

fn sync_file(path: &Path) -> Result<()> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?
        .sync_all()?;
    Ok(())
}

/// Where this library stands in sharing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncStatus {
    pub library_id: String,
    /// True for a copy that pulls from a shared library.
    pub copy: bool,
    /// Address of the shared library this copy syncs with.
    pub remote: Option<String>,
    /// The shared library snapshot of the last pull.
    pub cursor: Option<i64>,
    /// Every edit this library has recorded, including ones replayed from copies.
    /// Zero means it holds nothing a person put there.
    pub edits: i64,
    pub pending: i64,
    pub conflicts: i64,
    pub rejected: i64,
}

impl Library {
    pub fn sync_status(&self, c: &Control) -> Result<SyncStatus> {
        let conn = self.connect(true, c)?;
        conn.execute_batch("BEGIN")?;
        let state = role(&conn)?;
        let library_id: String =
            conn.query_row("SELECT id FROM catalog.library", [], |r| r.get(0))?;
        let (edits, pending, conflicts, rejected) = conn.query_row(
            "SELECT count(*),count(*) FILTER (status='pending'),count(*) FILTER (status='conflict'),count(*) FILTER (status='rejected') FROM catalog.operations",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        conn.execute_batch("COMMIT")?;
        Ok(SyncStatus {
            library_id,
            copy: state.is_some(),
            remote: state.as_ref().map(|s| s.remote_url.clone()),
            cursor: state.and_then(|s| s.cursor),
            edits,
            pending,
            conflicts,
            rejected,
        })
    }

    /// Create an empty replica of the shared library with this identity, served at
    /// `remote_url`.
    pub fn initialize_replica(
        &self,
        remote_library: &str,
        remote_url: &str,
        c: &Control,
    ) -> Result<()> {
        if remote_library.is_empty() {
            return Err(Error::new(
                "invalid_arguments",
                "Supply the shared library identity",
            ));
        }
        if self.root.join("catalog.sqlite").exists() {
            return Err(Error::new(
                "invalid_destination",
                "Choose an empty folder for the new copy",
            ));
        }
        let _life = self.lifecycle(c)?;
        let _writer = self.writer(c)?;
        let conn = self.initialize_catalog(c, false, remote_library, 0)?;
        // Pulled telemetry goes straight to Parquet: SQLite inlining would normalize NaN payloads.
        conn.execute_batch(
            "CALL lake.set_option('data_inlining_row_limit', 0, schema => 'telemetry')",
        )?;
        conn.execute_batch("BEGIN")?;
        conn.execute(
            "INSERT INTO catalog.sync_state VALUES ('replica',?,?,NULL)",
            [remote_library, remote_url],
        )?;
        conn.execute_batch("COMMIT")?;
        Ok(())
    }

    /// Make this library a copy of the shared library `remote_library` served at
    /// `remote_url`. With `send`, its edits wait to be pushed to an empty server.
    /// For a populated server use merge_replica. Without send, edits and history are deleted. Either way
    /// the first pull replaces every shared table with the shared library's version.
    /// Returns how many edits wait to be pushed.
    pub fn link_replica(
        &self,
        remote_library: &str,
        remote_url: &str,
        send: bool,
        c: &Control,
    ) -> Result<i64> {
        self.prepare_link(remote_library, remote_url, send, None, c)
    }

    pub(crate) fn merge_replica(
        &self,
        remote_library: &str,
        remote_url: &str,
        shared: &MergeCatalog,
        c: &Control,
    ) -> Result<i64> {
        if shared.library_id != remote_library {
            return Err(Error::new(
                "invalid_response",
                "The shared library changed. Try linking again",
            ));
        }
        self.prepare_link(remote_library, remote_url, true, Some(shared), c)
    }

    fn prepare_link(
        &self,
        remote_library: &str,
        remote_url: &str,
        send: bool,
        shared: Option<&MergeCatalog>,
        c: &Control,
    ) -> Result<i64> {
        if remote_library.is_empty() {
            return Err(Error::new(
                "invalid_arguments",
                "Supply the shared library identity",
            ));
        }
        let _life = self.lifecycle(c)?;
        let _writer = self.writer(c)?;
        let conn = self.connect(false, c)?;
        if let Some(state) = role(&conn)? {
            return Err(Error::new(
                "invalid_destination",
                format!("This library is already a copy of {}", state.remote_url),
            ));
        }
        let replayed: i64 = conn.query_row(
            "SELECT count(*) FROM catalog.operations WHERE status<>'local'",
            [],
            |r| r.get(0),
        )?;
        if replayed > 0 {
            return Err(Error::new(
                "invalid_destination",
                "This library is shared with copies, so it can't become a copy itself",
            ));
        }
        // Pulled telemetry goes straight to Parquet: SQLite inlining would normalize NaN payloads.
        conn.execute_batch(
            "CALL lake.set_option('data_inlining_row_limit', 0, schema => 'telemetry')",
        )?;
        conn.execute_batch("BEGIN")?;
        let result = (|| -> Result<i64> {
            if send {
                conn.execute(
                    "UPDATE catalog.operations SET status='pending' WHERE status='local'",
                    [],
                )?;
                merge::prepare_operations(&conn, remote_library, shared, c)?;
            } else {
                conn.execute_batch(
                    "DELETE FROM catalog.operations; DELETE FROM catalog.history; DELETE FROM catalog.history_operations;",
                )?;
            }
            conn.execute(
                "INSERT INTO catalog.sync_state VALUES ('replica',?,?,NULL)",
                [remote_library, remote_url],
            )?;
            Ok(conn.query_row(
                "SELECT count(*) FROM catalog.operations WHERE status='pending'",
                [],
                |r| r.get(0),
            )?)
        })();
        match result {
            Ok(pending) => {
                conn.execute_batch("COMMIT")?;
                Ok(pending)
            }
            Err(error) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    /// Replay an operation pushed by a replica. Replaying the same identity again
    /// reports it applied without changing anything.
    pub fn apply_operation(
        &self,
        operation_id: &str,
        operation: &Operation,
        original: Option<&Path>,
        c: &Control,
    ) -> Result<OperationOutcome> {
        if operation_id.is_empty() || operation_id.len() > 128 {
            return Err(Error::new(
                "invalid_arguments",
                "Operation IDs must be 1ÃƒÂ¢Ã¢â€šÂ¬Ã¢â‚¬Å“128 bytes",
            ));
        }
        {
            let conn = self.connect(true, c)?;
            if role(&conn)?.is_some() {
                return Err(Error::new(
                    "invalid_destination",
                    "Only the shared library accepts pushed edits",
                ));
            }
            let applied: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM catalog.operations WHERE operation_id=?)",
                [operation_id],
                |r| r.get(0),
            )?;
            if applied {
                return Ok(OperationOutcome {
                    status: OperationStatus::Applied,
                    error: None,
                });
            }
        }
        let origin = Origin::remote(operation_id);
        let result = match operation {
            Operation::CreateRobot {
                robot_id,
                name,
                season,
                team,
            } => self
                .create_robot_as(robot_id, name, *season, *team, &origin, c)
                .map(drop),
            Operation::Import(import) => match original {
                Some(original) => self.replay_import(import, original, &origin, c).map(drop),
                None => Err(Error::new(
                    "invalid_arguments",
                    "Upload the original log before its import",
                )),
            },
            Operation::UpdatePractice {
                robot_id,
                session_id,
                name,
                tags,
                previous_name,
                previous_tags,
            } => self.update_practice_as(
                robot_id,
                session_id,
                name,
                tags,
                Some((previous_name, previous_tags)),
                &origin,
                c,
            ),
            Operation::SaveSignal {
                robot_id,
                signal_id,
                expected_revision,
                input,
            } => self
                .save_signal_as(robot_id, signal_id, *expected_revision, input, &origin, c)
                .map(drop),
            Operation::RemoveSignal {
                robot_id,
                signal_id,
                expected_revision,
            } => self.remove_signal_as(robot_id, signal_id, *expected_revision, &origin, c),
            Operation::SetQueryName {
                name_kind,
                entity_id,
                expected_revision,
                name,
            } => self.set_query_name_as(name_kind, entity_id, *expected_revision, name, &origin, c),
            Operation::EstablishAlignment {
                session_id,
                reference,
                previous_reference,
            } => self.establish_alignment_as(
                session_id,
                reference.as_deref(),
                alignment::Expected::Reference(previous_reference.as_deref()),
                &origin,
                c,
            ),
            Operation::ApplyAlignmentCandidate { candidate_json } => {
                self.replay_alignment_candidate(candidate_json, &origin, c)
            }
            Operation::SaveKnowledge(request) => {
                if request.operation_id != operation_id {
                    Err(Error::new(
                        "invalid_arguments",
                        "Knowledge operation identity differs from its request",
                    ))
                } else {
                    self.knowledge_save_as(request, &origin, c).map(drop)
                }
            }
        };
        match result {
            Ok(()) => Ok(OperationOutcome {
                status: OperationStatus::Applied,
                error: None,
            }),
            Err(error) => classify(error),
        }
    }

    /// Replica edits waiting to be pushed, oldest first.
    pub fn pending_operations(&self, c: &Control) -> Result<Vec<PendingOperation>> {
        let conn = self.connect(true, c)?;
        let mut statement = conn.prepare("SELECT sequence,operation_id,request_json FROM catalog.operations WHERE status='pending' ORDER BY sequence")?;
        let rows = statement
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(sequence, operation_id, request)| {
                let operation: Operation =
                    serde_json::from_str(&request).map_err(|e| Error::new("invalid_catalog", e))?;
                let original = match &operation {
                    Operation::Import(import) => Some(self.root.join(format!(
                        "originals/{}.{}",
                        import::file_id(&import.sha256),
                        import.format
                    ))),
                    _ => None,
                };
                Ok(PendingOperation {
                    sequence,
                    operation_id,
                    operation,
                    original,
                })
            })
            .collect()
    }

    /// Edits the shared library didn't apply, oldest first. A conflict's local effect
    /// was replaced by the shared version at the next pull.
    pub fn sync_problems(&self, c: &Control) -> Result<Vec<SyncProblem>> {
        let conn = self.connect(true, c)?;
        let mut statement = conn.prepare("SELECT operation_id,request_json,outcome_json FROM catalog.operations WHERE status IN ('conflict','rejected') ORDER BY sequence")?;
        let rows = statement
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(operation_id, request, outcome)| {
                let invalid = |e: serde_json::Error| Error::new("invalid_catalog", e);
                let operation: Operation = serde_json::from_str(&request).map_err(invalid)?;
                let outcome: OperationOutcome = serde_json::from_str(&outcome).map_err(invalid)?;
                Ok(SyncProblem {
                    operation_id,
                    edit: operation.describe(),
                    status: outcome.status,
                    error: outcome.error,
                })
            })
            .collect()
    }

    /// Stop listing a conflict or refused edit once someone has reviewed it.
    pub fn dismiss_problem(&self, operation_id: &str, c: &Control) -> Result<()> {
        let _life = self.lifecycle(c)?;
        let _writer = self.writer(c)?;
        let conn = self.connect(false, c)?;
        conn.execute_batch("BEGIN")?;
        let changed = conn.execute(
            "UPDATE catalog.operations SET status='dismissed' WHERE operation_id=? AND status IN ('conflict','rejected')",
            [operation_id],
        )?;
        if changed != 1 {
            return Err(Error::new(
                "missing_entity",
                "This edit is no longer waiting for review",
            ));
        }
        conn.execute_batch("COMMIT")?;
        Ok(())
    }

    /// Record the server's answer to a pushed operation.
    pub fn mark_operation(
        &self,
        operation_id: &str,
        outcome: &OperationOutcome,
        c: &Control,
    ) -> Result<()> {
        let _life = self.lifecycle(c)?;
        let _writer = self.writer(c)?;
        let conn = self.connect(false, c)?;
        conn.execute_batch("BEGIN")?;
        let status = match outcome.status {
            OperationStatus::Applied => "pushed",
            OperationStatus::Conflict => "conflict",
            OperationStatus::Rejected => "rejected",
        };
        let changed = conn.execute(
            "UPDATE catalog.operations SET status=?,outcome_json=? WHERE operation_id=? AND status='pending'",
            params![status, json(outcome)?, operation_id],
        )?;
        if changed != 1 {
            return Err(Error::new(
                "missing_entity",
                "No pending edit has this operation ID",
            ));
        }
        conn.execute_batch("COMMIT")?;
        Ok(())
    }

    /// Write every shared change after `after` (or the whole library) into a new directory.
    pub fn export_changes(
        &self,
        after: Option<i64>,
        destination: &Path,
        c: &Control,
    ) -> Result<ChangeSet> {
        std::fs::create_dir(destination)?;
        for name in ["catalog", "telemetry", "originals"] {
            std::fs::create_dir(destination.join(name))?;
        }
        let _life = self.lifecycle(c)?;
        let conn = self.connect(true, c)?;
        let _interrupt = InterruptGuard::start(&conn, c)?;
        conn.execute_batch("BEGIN")?;
        if role(&conn)?.is_some() {
            return Err(Error::new(
                "invalid_destination",
                "Export changes from the shared library, not a copy",
            ));
        }
        let (library_id, schema_version): (String, i64) =
            conn.query_row("SELECT id,schema_version FROM catalog.library", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        let cursor = head(&conn)?;
        if after.is_some_and(|after| after > cursor || after < 0) {
            return Err(Error::new(
                "invalid_arguments",
                "The cursor is not from this shared library",
            ));
        }
        let mut tables = Vec::new();
        let mut originals = Vec::new();
        let mut sources = BTreeMap::new();
        let mut removed = BTreeSet::new();
        for (table, columns) in shared_tables(&conn)? {
            c.check()?;
            let list = column_list(&columns);
            let (inserted, deleted) = match after {
                None => (
                    format!(
                        "SELECT {list} FROM catalog.{} AT (VERSION => {cursor})",
                        names::quote_identifier(&table)
                    ),
                    None,
                ),
                Some(after) if after == cursor => continue,
                Some(after) => {
                    let (inserted, deleted) = net_changes(&table, &list, after, cursor);
                    (inserted, Some(deleted))
                }
            };
            let mut change = TableChange {
                name: table.clone(),
                deleted: 0,
                inserted: 0,
            };
            for (kind, query) in [("inserted", Some(&inserted)), ("deleted", deleted.as_ref())] {
                let Some(query) = query else { continue };
                let path = destination.join(format!("catalog/{table}.{kind}.parquet"));
                let rows = conn.execute(
                    &format!("COPY ({query}) TO {} (FORMAT parquet)", path_sql(&path)),
                    [],
                )? as u64;
                if rows == 0 {
                    std::fs::remove_file(&path)?;
                    continue;
                }
                if table == "files" && kind == "inserted" {
                    let mut statement = conn.prepare(&format!(
                        "SELECT sha256,byte_length,retained_path FROM read_parquet({})",
                        path_sql(&path)
                    ))?;
                    for row in statement.query_map([], |r| {
                        Ok(Original {
                            sha256: r.get(0)?,
                            byte_length: r.get(1)?,
                            path: r.get(2)?,
                        })
                    })? {
                        c.check()?;
                        let original = row?;
                        let path = original.checked_path()?;
                        let copy = destination.join(path);
                        if std::fs::hard_link(self.root.join(path), &copy).is_err() {
                            std::fs::copy(self.root.join(path), &copy)?;
                        }
                        originals.push(original);
                    }
                }
                if table == "sources" {
                    let mut statement = conn.prepare(&format!(
                        "SELECT id,robot_id FROM read_parquet({})",
                        path_sql(&path)
                    ))?;
                    for row in statement
                        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                    {
                        let (source, robot) = row?;
                        if kind == "inserted" {
                            sources.insert(source, robot);
                        } else {
                            removed.insert(source);
                        }
                    }
                }
                if kind == "inserted" {
                    change.inserted = rows;
                } else {
                    change.deleted = rows;
                }
            }
            if change.inserted > 0 || change.deleted > 0 {
                tables.push(change);
            }
        }
        let removed_sources = removed
            .into_iter()
            .filter(|source| !sources.contains_key(source))
            .collect();
        let mut changed = Vec::new();
        for (source, robot) in sources {
            c.check()?;
            let path = destination.join(format!("telemetry/{source}.parquet"));
            let rows = conn.execute(
                &format!(
                    "COPY (SELECT * FROM {} AT (VERSION => {cursor}) WHERE source_id={}) TO {} (FORMAT parquet)",
                    telemetry_table(&robot),
                    literal(&source),
                    path_sql(&path)
                ),
                [],
            )? as u64;
            changed.push(SourceChange {
                source_id: source,
                robot_id: robot,
                rows,
            });
        }
        conn.execute_batch("COMMIT")?;
        let set = ChangeSet {
            format: CHANGE_SET_FORMAT,
            library_id,
            schema_version,
            after,
            cursor,
            tables,
            sources: changed,
            originals,
            removed_sources,
        };
        let manifest = destination.join("manifest.json");
        std::fs::write(
            &manifest,
            serde_json::to_vec_pretty(&set).map_err(|e| Error::new("serialization", e))?,
        )?;
        sync_file(&manifest)?;
        Ok(set)
    }

    /// Discard this copy's unconfirmed edits and apply a change set from the shared library.
    pub fn apply_changes(&self, directory: &Path, c: &Control) -> Result<PullOutcome> {
        let set: ChangeSet =
            serde_json::from_slice(&std::fs::read(directory.join("manifest.json"))?)
                .map_err(|e| Error::new("invalid_arguments", format!("Invalid change set: {e}")))?;
        if set.format != CHANGE_SET_FORMAT || set.schema_version != storage::SCHEMA_VERSION {
            return Err(Error::new(
                "incompatible_version",
                "The shared library uses another version of Hawk Scope. Update both to the same version",
            ));
        }
        let _life = self.lifecycle(c)?;
        let _writer = self.writer(c)?;
        let conn = self.connect(false, c)?;
        let state = role(&conn)?.ok_or_else(|| {
            Error::new(
                "invalid_destination",
                "Only a copy of the shared library can pull changes",
            )
        })?;
        if state.remote_library != set.library_id {
            return Err(Error::new(
                "invalid_arguments",
                "These changes belong to another shared library",
            ));
        }
        if state.cursor != set.after {
            return Err(Error::new(
                "stale_cursor",
                "These changes don't continue from this copy's last pull. Pull again",
            ));
        }
        let pending: i64 = conn.query_row(
            "SELECT count(*) FROM catalog.operations WHERE status='pending'",
            [],
            |r| r.get(0),
        )?;
        if pending > 0 {
            return Err(Error::new(
                "push_required",
                format!("{pending} edits haven't been pushed yet. Push them before pulling"),
            ));
        }
        // An assignment or regeneration alone never transfers the original.
        // Verify existing originals too, including files retained before linking.
        for original in &set.originals {
            let path = original.checked_path()?;
            let target = self.root.join(path);
            let staged = directory.join(path);
            let present = target.exists();
            let file = if present { &target } else { &staged };
            let (digest, length) = import::review::fingerprint(file, c)?;
            if digest != original.sha256 || length != original.byte_length {
                return Err(Error::new(
                    "invalid_catalog",
                    format!(
                        "{path} doesn't match its file hash. Restore the original and try again"
                    ),
                ));
            }
            if !present {
                let mut temp = tempfile::NamedTempFile::new_in(self.root.join("staging"))?;
                std::io::copy(&mut std::fs::File::open(file)?, &mut temp)?;
                temp.as_file().sync_all()?;
                temp.persist_noclobber(target).map_err(|e| e.error)?;
            }
        }
        let _interrupt = InterruptGuard::start(&conn, c)?;
        let first = state.cursor.is_none();
        conn.execute_batch("BEGIN")?;
        let result = (|| -> Result<PullOutcome> {
            let tables = shared_tables(&conn)?;
            // A linked library's own rows are replaced by the shared library's.
            let rewound_tables = if first {
                clear_shared(&conn, &tables, c)?
            } else {
                rewind(&conn, &tables, c)?
            };
            let mut changed_tables = 0;
            for change in &set.tables {
                c.check()?;
                let Some((_, columns)) = tables.iter().find(|(name, _)| name == &change.name)
                else {
                    return Err(Error::new(
                        "invalid_arguments",
                        format!("Unknown catalog table {}", change.name),
                    ));
                };
                let list = column_list(columns);
                let relation = |kind: &str, rows: u64| {
                    if rows == 0 {
                        format!(
                            "SELECT {list} FROM catalog.{} WHERE false",
                            names::quote_identifier(&change.name)
                        )
                    } else {
                        format!(
                            "SELECT {list} FROM read_parquet({})",
                            path_sql(
                                &directory.join(format!("catalog/{}.{kind}.parquet", change.name))
                            )
                        )
                    }
                };
                apply_delta(
                    &conn,
                    &change.name,
                    columns,
                    &relation("deleted", change.deleted),
                    &relation("inserted", change.inserted),
                )?;
                changed_tables += 1;
            }
            ensure_telemetry_tables(&conn)?;
            for source in &set.removed_sources {
                delete_telemetry(&conn, source)?;
            }
            for source in &set.sources {
                c.check()?;
                conn.execute(
                    &format!(
                        "DELETE FROM {} WHERE source_id=?",
                        telemetry_table(&source.robot_id)
                    ),
                    [&source.source_id],
                )?;
                if source.rows > 0 {
                    conn.execute_batch(&format!(
                        "INSERT INTO {} SELECT * FROM read_parquet({})",
                        telemetry_table(&source.robot_id),
                        path_sql(
                            &directory.join(format!("telemetry/{}.parquet", source.source_id))
                        )
                    ))?;
                }
            }
            // A copy takes the shared library's identity, which reviewed alignments name.
            conn.execute("UPDATE catalog.library SET id=?", [&set.library_id])?;
            recovery::reconstruct(&conn, c)?;
            drop_unpublished_views(&conn)?;
            // Delete and insert: the next pull finds its base from this insert.
            conn.execute("DELETE FROM catalog.sync_state", [])?;
            conn.execute(
                "INSERT INTO catalog.sync_state VALUES ('replica',?,?,?)",
                params![set.library_id, state.remote_url, set.cursor],
            )?;
            conn.execute(
                "UPDATE catalog.operations SET status='synced' WHERE status='pushed'",
                [],
            )?;
            // Shared rows carry the server's sequence numbers; stay ahead of them.
            conn.execute_batch("UPDATE catalog.library SET modified_sequence=greatest(modified_sequence,(SELECT coalesce(max(modified_sequence),0) FROM catalog.sessions),(SELECT coalesce(max(modified_sequence),0) FROM catalog.sources),(SELECT coalesce(max(created_sequence),0) FROM catalog.robots))+1")?;
            c.check()?;
            Ok(PullOutcome {
                cursor: set.cursor,
                rewound_tables,
                changed_tables,
                sources: set.sources.len(),
            })
        })();
        match result {
            Ok(outcome) => {
                conn.execute_batch("COMMIT")?;
                if first {
                    self.remove_unused_originals(&conn)?;
                }
                Ok(outcome)
            }
            Err(error) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    /// Keep the evidence for refused imports so a merge conflict never
    /// removes the only local copy of a log.
    fn remove_unused_originals(&self, conn: &Connection) -> Result<()> {
        let mut used: BTreeSet<String> = conn
            .prepare("SELECT retained_path FROM catalog.files")?
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        let mut failed = conn.prepare(
            "SELECT request_json FROM catalog.operations WHERE kind='import' AND status IN ('conflict','rejected')",
        )?;
        for request in failed.query_map([], |r| r.get::<_, String>(0))? {
            if let Operation::Import(import) =
                serde_json::from_str(&request?).map_err(|e| Error::new("invalid_catalog", e))?
            {
                used.insert(format!(
                    "originals/{}.{}",
                    import::file_id(&import.sha256),
                    import.format
                ));
            }
        }
        for entry in std::fs::read_dir(self.root.join("originals"))? {
            let entry = entry?;
            let relative = format!("originals/{}", entry.file_name().to_string_lossy());
            if entry.file_type()?.is_file() && !used.contains(&relative) {
                std::fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}

/// Empty every shared table and drop all telemetry. Returns how many tables had rows.
fn clear_shared(conn: &Connection, tables: &[(String, Vec<String>)], c: &Control) -> Result<usize> {
    let mut cleared = 0;
    for (table, _) in tables {
        c.check()?;
        let removed = conn.execute(
            &format!("DELETE FROM catalog.{}", names::quote_identifier(table)),
            [],
        )?;
        if removed > 0 {
            cleared += 1;
        }
    }
    let telemetry: Vec<String> = conn
        .prepare("SELECT table_name FROM duckdb_tables() WHERE database_name='lake' AND schema_name='telemetry'")?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    for table in telemetry {
        conn.execute_batch(&format!(
            "DROP TABLE telemetry.{}",
            names::quote_identifier(&table)
        ))?;
    }
    // No robots remain, so every published view goes; the pull publishes again.
    drop_unpublished_views(conn)?;
    Ok(cleared)
}

/// Return the shared tables to the state of the last pull. Returns how many tables changed.
fn rewind(conn: &Connection, tables: &[(String, Vec<String>)], c: &Control) -> Result<usize> {
    let current = head(conn)?;
    // The last pull (or the copy's creation) is the last snapshot that wrote sync_state.
    let base: i64 = conn.query_row(
        &format!(
            "SELECT max(snapshot_id) FROM ducklake_table_changes('lake','catalog','sync_state',0,{current}) WHERE change_type='insert'"
        ),
        [],
        |r| r.get(0),
    )?;
    if current == base {
        return Ok(0);
    }
    // Capture every local change before modifying anything in this transaction.
    // Raw change rows, not net ones: a regeneration updates a source row in place.
    let touched: Vec<(String, String)> = {
        let mut statement = conn.prepare(&format!(
            "SELECT DISTINCT id,robot_id FROM ducklake_table_changes('lake','catalog','sources',{},{current})",
            base + 1
        ))?;
        statement
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?
    };
    let robots_at_base: BTreeSet<String> = conn
        .prepare(&format!(
            "SELECT id FROM catalog.robots AT (VERSION => {base})"
        ))?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    let robots_now: Vec<String> = conn
        .prepare("SELECT id FROM catalog.robots")?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    let mut changed = Vec::new();
    for (index, (table, columns)) in tables.iter().enumerate() {
        c.check()?;
        let list = column_list(columns);
        let (added, removed) = net_changes(table, &list, base, current);
        conn.execute_batch(&format!(
            "CREATE OR REPLACE TEMP TABLE hawk_sync_added_{index} AS {added};
             CREATE OR REPLACE TEMP TABLE hawk_sync_removed_{index} AS {removed};"
        ))?;
        let rows: i64 = conn.query_row(
            &format!("SELECT (SELECT count(*) FROM hawk_sync_added_{index})+(SELECT count(*) FROM hawk_sync_removed_{index})"),
            [],
            |r| r.get(0),
        )?;
        if rows > 0 {
            changed.push(index);
        }
    }
    for &index in &changed {
        let (table, columns) = &tables[index];
        let list = column_list(columns);
        apply_delta(
            conn,
            table,
            columns,
            &format!("SELECT {list} FROM hawk_sync_added_{index}"),
            &format!("SELECT {list} FROM hawk_sync_removed_{index}"),
        )?;
    }
    for (source, robot) in &touched {
        if robots_at_base.contains(robot) {
            conn.execute(
                &format!("DELETE FROM {} WHERE source_id=?", telemetry_table(robot)),
                [source],
            )?;
            conn.execute(
                &format!(
                    "INSERT INTO {table} SELECT * FROM {table} AT (VERSION => {base}) WHERE source_id=?",
                    table = telemetry_table(robot)
                ),
                [source],
            )?;
        }
    }
    for robot in robots_now {
        if !robots_at_base.contains(&robot) {
            conn.execute_batch(&format!("DROP TABLE IF EXISTS {}", telemetry_table(&robot)))?;
        }
    }
    Ok(changed.len())
}

fn ensure_telemetry_tables(conn: &Connection) -> Result<()> {
    let robots: Vec<String> = conn
        .prepare("SELECT id FROM catalog.robots WHERE NOT EXISTS (SELECT 1 FROM duckdb_tables() WHERE database_name='lake' AND schema_name='telemetry' AND table_name='robot_' || id)")?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    for robot in robots {
        conn.execute_batch(&storage::create_payload_table_sql(&robot))?;
    }
    Ok(())
}

/// Remove publications of robots and relations that the rewind or pull retired.
fn drop_unpublished_views(conn: &Connection) -> Result<()> {
    conn.execute_batch("DELETE FROM catalog.raw_publications WHERE robot_id NOT IN (SELECT id FROM catalog.robots); DELETE FROM catalog.published_columns WHERE robot_id NOT IN (SELECT id FROM catalog.robots);")?;
    let mut published = BTreeSet::new();
    for hashes in conn
        .prepare("SELECT relation_hashes FROM catalog.raw_publications")?
        .query_map([], |r| r.get::<_, String>(0))?
    {
        let hashes: BTreeMap<String, String> = serde_json::from_str(&hashes?)
            .map_err(|e| Error::new("publication_incompatible", e))?;
        published.extend(hashes.into_keys());
    }
    let views: Vec<(String, String)> = conn
        .prepare("SELECT schema_name,view_name FROM duckdb_views() WHERE database_name='lake' AND schema_name IN ('raw','observations','epochs','signals')")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    for (schema, view) in views {
        // Raw relations are keyed by their plain name, readable ones by the quoted alias.
        let quoted = names::quote_identifier(&view);
        if !published.contains(&format!("{schema}.{view}"))
            && !published.contains(&format!("{schema}.{quoted}"))
        {
            conn.execute_batch(&format!("DROP VIEW {schema}.{quoted}"))?;
        }
    }
    Ok(())
}

fn delete_telemetry(conn: &Connection, source: &str) -> Result<()> {
    let robots: Vec<String> = conn
        .prepare("SELECT table_name FROM duckdb_tables() WHERE database_name='lake' AND schema_name='telemetry'")?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    for table in robots {
        conn.execute(
            &format!(
                "DELETE FROM telemetry.{} WHERE source_id=?",
                names::quote_identifier(&table)
            ),
            [source],
        )?;
    }
    Ok(())
}
