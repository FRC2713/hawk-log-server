use super::*;
use duckdb::{params, types::Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{Read, Write},
};
use wpilog_polars::datalog::{DataLogReader, DataLogRecord};
#[cfg(feature = "native-server")]
pub mod native;
mod observations;
pub(crate) mod regenerate;
pub(super) mod signal_registry;
pub use regenerate::RegenerationOutcome;
pub mod review;
pub const HOOT_DECODER: &str = "hoot-polars@5d0a8564a05f9936f2ff0a6ca8e8e9d8544f8703";
pub const DECODER: &str = "wpilog-polars@073dbec7f4a54ca2aeb25d2fb98599c53c51bd44";
#[derive(Debug, Clone, Serialize)]
pub struct ImportOutcome {
    pub status: String,
    pub source_id: String,
    pub robot_id: String,
    pub observations: i64,
}
/// Permission applies only to the submitted import attempt.
#[derive(Debug, Clone, Copy, Default)]
pub struct ImportOptions {
    pub allow_additional_robot: bool,
}
/// An explicit destination never infers match identity or aligns clocks.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ImportDestination {
    CreateSession { label: String },
    AttachSession { session_id: String },
}
#[derive(Debug, Clone)]
pub struct ImportSelection {
    pub destination: ImportDestination,
    /// Only an explicitly selected directory establishes a shared run.
    pub run_directory: Option<PathBuf>,
}
struct Assignment {
    session: String,
    recording: String,
    label: Option<String>,
    run_directory: Option<PathBuf>,
}
pub fn hoot_evidence(path: &Path) -> serde_json::Value {
    let header = (|| -> Result<hoot_polars::HootHeader> {
        require_regular_file(path)?;
        let mut bytes = [0; hoot_polars::header::HEADER_LEN];
        File::open(path)?.read_exact(&mut bytes)?;
        Ok(hoot_polars::HootHeader::parse(&bytes)?)
    })();
    serde_json::json!({"filename_suggestion": path.file_stem().unwrap_or_default().to_string_lossy(), "header_evidence": header.as_ref().ok(), "header_error": header.as_ref().err(), "choices": ["create_session", "attach_session"], "association_inferred": false})
}
pub fn is_hoot(path: &Path) -> bool {
    path.extension()
        .is_some_and(|v| v.eq_ignore_ascii_case("hoot"))
}
/// Enumerate a declared run deterministically; arbitrary loose-file parents are never runs.
pub fn run_files(directory: &Path) -> Result<Vec<PathBuf>> {
    run_files_with_control(directory, &Control::default())
}
pub fn run_files_with_control(directory: &Path, c: &Control) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    collect_run_files(directory, c, &mut files, &mut |_| Ok(()))?;
    files.sort();
    if files.is_empty() {
        return Err(Error::new(
            "invalid_arguments",
            "Selected run contains no Hoot files",
        ));
    }
    Ok(files)
}
// Keep discovered paths in the caller's buffer even if traversal stops.
fn collect_run_files(
    directory: &Path,
    c: &Control,
    files: &mut Vec<PathBuf>,
    discovered: &mut impl FnMut(&Path) -> Result<()>,
) -> Result<()> {
    c.check()?;
    for entry in std::fs::read_dir(directory)? {
        c.check()?;
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect_run_files(&entry.path(), c, files, discovered)?;
        } else if kind.is_file() && is_hoot(&entry.path()) {
            files.push(entry.path());
            discovered(files.last().unwrap())?;
            c.check()?;
        }
    }
    Ok(())
}
fn require_regular_file(path: &Path) -> Result<()> {
    if !std::fs::metadata(path)?.is_file() {
        return Err(Error::new(
            "invalid_arguments",
            "Import input must be a regular file",
        ));
    }
    Ok(())
}

/// Content overlap is evidence for an explicit attachment choice, never proof
/// that the user intended to resume an earlier loose group.
fn loose_create_choice(
    conn: &duckdb::Connection,
    robot: &str,
    fingerprints: impl Iterator<Item = (String, i64)>,
) -> Result<Option<Error>> {
    let mut sessions = Vec::new();
    let mut has_new = false;
    let mut statement = conn.prepare("SELECT DISTINCT r.session_id FROM catalog.sources s JOIN catalog.files f USING(sha256) JOIN catalog.recordings r ON r.id=s.recording_id JOIN catalog.sessions session ON session.id=r.session_id WHERE s.robot_id=? AND session.robot_id=? AND s.sha256=? AND f.byte_length=?")?;
    for (digest, length) in fingerprints {
        let found = statement
            .query_map(params![robot, robot, digest, length], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        has_new |= found.is_empty();
        for session in found {
            if !sessions.contains(&session) {
                sessions.push(session);
            }
        }
    }
    if has_new && !sessions.is_empty() {
        sessions.sort();
        let mut error = Error::new(
            "required_choice",
            format!(
                "Loose input mixes committed and new content; explicitly attach to a session before importing. Committed sessions: {}",
                sessions.join(", ")
            ),
        );
        error.details = Some(
            serde_json::json!({"committed_session_ids": sessions, "choices": ["attach_session"]}),
        );
        return Ok(Some(error));
    }
    Ok(None)
}

fn hoot_value(value: hoot_polars::SignalValue) -> Value {
    use hoot_polars::SignalValue as H;
    match value {
        H::Raw(v) => Value::Blob(v),
        H::Boolean(v) => Value::Boolean(v),
        H::Int64(v) => Value::BigInt(v),
        H::Float32(v) => Value::Float(v),
        H::Float64(v) => Value::Double(v),
        H::String(v) => Value::Text(v),
        H::BooleanArray(v) => Value::List(v.into_iter().map(Value::Boolean).collect()),
        H::Int64Array(v) => Value::List(v.into_iter().map(Value::BigInt).collect()),
        H::Float32Array(v) => Value::List(v.into_iter().map(Value::Float).collect()),
        H::Float64Array(v) => Value::List(v.into_iter().map(Value::Double).collect()),
        H::StringArray(v) => Value::List(v.into_iter().map(Value::Text).collect()),
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct ImportFileResult {
    #[serde(serialize_with = "serialize_path_display")]
    pub path: PathBuf,
    #[serde(flatten)]
    pub outcome: ImportFileOutcome,
}
fn serialize_path_display<S: serde::Serializer>(
    path: &Path,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_str(&path.display())
}
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ImportFileOutcome {
    Completed { data: ImportOutcome },
    Failed { error: Error },
    NotAttempted { error: Error },
}
impl ImportFileOutcome {
    fn progress_phase(&self) -> ImportPhase {
        match self {
            Self::Completed { .. } => ImportPhase::Completed,
            Self::Failed { .. } => ImportPhase::Failed,
            Self::NotAttempted { .. } => ImportPhase::NotAttempted,
        }
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct ImportBatchOutcome {
    pub complete: bool,
    pub files: Vec<ImportFileResult>,
}
struct Field {
    id: String,
    entry: u32,
    lifecycle: i64,
    name: String,
    declared: String,
    metadata: String,
    sql_type: &'static str,
}
#[derive(Default)]
struct MatchIdentity {
    event: Option<String>,
    number: Option<i64>,
    kind: Option<i64>,
}
fn metadata_topic(name: &str) -> Option<&str> {
    [
        "/DriverStation/",
        "/FMSInfo/",
        "NT:/FMSInfo/",
        "/NT/FMSInfo/",
    ]
    .iter()
    .find_map(|prefix| name.strip_prefix(prefix))
}
pub(crate) fn sql_type(t: &str) -> &'static str {
    match t {
        "boolean" => "BOOLEAN",
        "int64" => "BIGINT",
        "float" => "FLOAT",
        "double" => "DOUBLE",
        "string" | "json" => "VARCHAR",
        "boolean[]" => "BOOLEAN[]",
        "int64[]" => "BIGINT[]",
        "float[]" => "FLOAT[]",
        "double[]" => "DOUBLE[]",
        "string[]" => "VARCHAR[]",
        _ => "BLOB",
    }
}
pub fn decode_value(r: &DataLogRecord<'_>, t: &str) -> Result<Value> {
    Ok(match t {
        "boolean" => Value::Boolean(r.get_boolean()?),
        "int64" => Value::BigInt(r.get_integer()?),
        "float" => Value::Float(r.get_float()?),
        "double" => Value::Double(r.get_double()?),
        "string" | "json" => Value::Text(r.get_string()),
        "boolean[]" => Value::List(
            r.get_boolean_array()
                .into_iter()
                .map(Value::Boolean)
                .collect(),
        ),
        "int64[]" => Value::List(
            r.get_integer_array()?
                .into_iter()
                .map(Value::BigInt)
                .collect(),
        ),
        "float[]" => Value::List(r.get_float_array()?.into_iter().map(Value::Float).collect()),
        "double[]" => Value::List(
            r.get_double_array()?
                .into_iter()
                .map(Value::Double)
                .collect(),
        ),
        "string[]" => Value::List(r.get_string_array()?.into_iter().map(Value::Text).collect()),
        _ => Value::Blob(r.data.to_vec()),
    })
}
impl Library {
    pub fn import(&self, input: &Path, robot: &str, c: &Control) -> Result<ImportOutcome> {
        self.import_with_progress(input, robot, c, |_| Ok(()))
    }
    /// Progress observers can cancel or fail an operation before publication.
    /// The observer must not start another writer operation on this library.
    pub fn import_with_progress(
        &self,
        input: &Path,
        robot: &str,
        c: &Control,
        progress: impl FnMut(ImportPhase) -> Result<()>,
    ) -> Result<ImportOutcome> {
        self.import_with_options_and_progress(input, robot, ImportOptions::default(), c, progress)
    }
    pub fn import_with_options(
        &self,
        input: &Path,
        robot: &str,
        options: ImportOptions,
        c: &Control,
    ) -> Result<ImportOutcome> {
        self.import_with_options_and_progress(input, robot, options, c, |_| Ok(()))
    }
    /// Files run in input order. Failures do not erase committed successes.
    /// Cancellation, timeout, disk exhaustion and uncertain publication stop the batch.
    pub fn import_batch(
        &self,
        inputs: &[PathBuf],
        robot: &str,
        options: ImportOptions,
        c: &Control,
    ) -> ImportBatchOutcome {
        self.import_batch_with_progress(inputs, robot, options, c, |_, _| Ok(()))
    }
    pub fn import_batch_with_progress(
        &self,
        inputs: &[PathBuf],
        robot: &str,
        options: ImportOptions,
        c: &Control,
        progress: impl FnMut(usize, ImportPhase) -> Result<()>,
    ) -> ImportBatchOutcome {
        self.import_batch_on(None, inputs, robot, options, c, progress)
    }
    fn import_batch_on(
        &self,
        conn: Option<&duckdb::Connection>,
        inputs: &[PathBuf],
        robot: &str,
        options: ImportOptions,
        c: &Control,
        mut progress: impl FnMut(usize, ImportPhase) -> Result<()>,
    ) -> ImportBatchOutcome {
        let mut stopped: Option<Error> = None;
        let mut complete = true;
        let files = inputs
            .iter()
            .enumerate()
            .map(|(index, path)| {
                let outcome = if let Some(error) = &stopped {
                    ImportFileOutcome::NotAttempted {
                        error: error.clone(),
                    }
                } else if let Err(error) = c.check() {
                    complete = false;
                    stopped = Some(error.clone());
                    ImportFileOutcome::NotAttempted { error }
                } else {
                    match self.import_assigned(
                        conn,
                        path,
                        robot,
                        options,
                        None,
                        c,
                        |phase| progress(index, phase),
                        None,
                    ) {
                        Ok(data) => ImportFileOutcome::Completed { data },
                        Err(error) => {
                            complete = false;
                            if matches!(
                                error.code.as_str(),
                                "cancelled" | "timeout" | "disk_full" | "indeterminate"
                            ) {
                                stopped = Some(error.clone());
                            }
                            ImportFileOutcome::Failed { error }
                        }
                    }
                };
                // Reporting an outcome cannot undo an already committed import.
                if let ImportFileOutcome::NotAttempted { error } = &outcome {
                    crate::diagnostics::import_not_attempted(path, error);
                }
                let _ = progress(index, outcome.progress_phase());
                ImportFileResult {
                    path: path.clone(),
                    outcome,
                }
            })
            .collect();
        ImportBatchOutcome { complete, files }
    }
    pub fn import_selection_with_progress(
        &self,
        inputs: &[PathBuf],
        robot: &str,
        options: ImportOptions,
        selection: &ImportSelection,
        c: &Control,
        progress: impl FnMut(usize, ImportPhase) -> Result<()>,
    ) -> Result<ImportBatchOutcome> {
        let (_life, conn) = (|| {
            let life = self.lifecycle(c)?;
            if !self.root.join("catalog.sqlite").exists() {
                return Err(Error::new(
                    "missing_library",
                    "Create a robot before import",
                ));
            }
            Ok((life, self.connect(false, c)?))
        })()
        .inspect_err(|error| {
            // These errors occur before import_selection_on takes responsibility
            // for reporting assignment preflight and per-file outcomes.
            for path in inputs {
                crate::diagnostics::import_not_attempted(path, error);
            }
        })?;
        self.import_selection_on(&conn, inputs, robot, options, selection, c, progress)
    }
    fn import_selection_on(
        &self,
        conn: &duckdb::Connection,
        inputs: &[PathBuf],
        robot: &str,
        options: ImportOptions,
        selection: &ImportSelection,
        c: &Control,
        progress: impl FnMut(usize, ImportPhase) -> Result<()>,
    ) -> Result<ImportBatchOutcome> {
        let result =
            self.import_selection_inner(conn, inputs, robot, options, selection, c, progress);
        // The inner function returns Err only during preflight, before any attempt.
        if let Err(error) = &result {
            for path in inputs {
                crate::diagnostics::import_not_attempted(path, error);
            }
        }
        result
    }
    fn import_selection_inner(
        &self,
        conn: &duckdb::Connection,
        inputs: &[PathBuf],
        robot: &str,
        options: ImportOptions,
        selection: &ImportSelection,
        c: &Control,
        mut progress: impl FnMut(usize, ImportPhase) -> Result<()>,
    ) -> Result<ImportBatchOutcome> {
        c.check()?;
        let (session, label) = match &selection.destination {
            ImportDestination::CreateSession { label } if !label.trim().is_empty() => {
                (id(), Some(label.trim().to_owned()))
            }
            ImportDestination::CreateSession { .. } => {
                return Err(Error::new("invalid_arguments", "Enter a session name"));
            }
            ImportDestination::AttachSession { session_id } => (session_id.clone(), None),
        };
        check_destination(conn, robot, c)?;
        // Check ownership before any per-file publication, even for duplicates.
        if label.is_none() {
            let count: i64 = conn.query_row(
                "SELECT count(*) FROM catalog.sessions WHERE id=? AND robot_id=?",
                params![session, robot],
                |r| r.get(0),
            )?;
            if count != 1 {
                return Err(Error::new(
                    "invalid_destination",
                    "Session does not belong to the destination robot",
                ));
            }
        }
        let run_directory = selection
            .run_directory
            .as_ref()
            .map(std::fs::canonicalize)
            .transpose()?;
        if let Some(directory) = &run_directory {
            if !directory.is_dir() {
                return Err(Error::new("invalid_arguments", "Run must be a directory"));
            }
            for path in inputs {
                if !std::fs::canonicalize(path)?.starts_with(directory) || !is_hoot(path) {
                    return Err(Error::new(
                        "invalid_arguments",
                        "Declared run inputs must be Hoot files inside the selected directory",
                    ));
                }
            }
        }
        let mut assignment = Assignment {
            session,
            recording: id(),
            label,
            run_directory,
        };
        self.recover_run_assignment_cached(conn, inputs, robot, &mut assignment, c, None)?;
        let mut files = Vec::new();
        let mut stopped: Option<Error> = None;
        for (index, path) in inputs.iter().enumerate() {
            if assignment.run_directory.is_none() {
                assignment.recording = id();
            }
            let outcome = if let Some(error) = &stopped {
                ImportFileOutcome::NotAttempted {
                    error: error.clone(),
                }
            } else {
                match self.import_assigned(
                    Some(conn),
                    path,
                    robot,
                    options,
                    Some(&assignment),
                    c,
                    |phase| progress(index, phase),
                    None,
                ) {
                    Ok(data) => ImportFileOutcome::Completed { data },
                    Err(error) => {
                        if matches!(
                            error.code.as_str(),
                            "cancelled" | "timeout" | "disk_full" | "indeterminate"
                        ) {
                            stopped = Some(error.clone());
                        }
                        ImportFileOutcome::Failed { error }
                    }
                }
            };
            if let ImportFileOutcome::NotAttempted { error } = &outcome {
                crate::diagnostics::import_not_attempted(path, error);
            }
            let _ = progress(index, outcome.progress_phase());
            files.push(ImportFileResult {
                path: path.clone(),
                outcome,
            });
        }
        Ok(ImportBatchOutcome {
            complete: files
                .iter()
                .all(|f| matches!(f.outcome, ImportFileOutcome::Completed { .. })),
            files,
        })
    }
    /// Resolve every committed anchor before importing any file: a repaired file
    /// may sort before the source that established this run on the first attempt.
    fn recover_run_assignment_cached(
        &self,
        conn: &duckdb::Connection,
        inputs: &[PathBuf],
        robot: &str,
        assignment: &mut Assignment,
        c: &Control,
        fingerprints: Option<&HashMap<PathBuf, Result<(String, i64)>>>,
    ) -> Result<()> {
        let Some(directory) = &assignment.run_directory else {
            return self.check_loose_destination(conn, inputs, robot, assignment, c);
        };
        let mut statement = conn.prepare("SELECT p.relative_path,s.sha256,f.byte_length,r.id,r.session_id FROM catalog.source_provenance p JOIN catalog.sources s ON s.id=p.source_id JOIN catalog.files f USING(sha256) JOIN catalog.recordings r ON r.id=s.recording_id JOIN catalog.sessions session ON session.id=r.session_id WHERE p.run_directory=? AND p.robot_id=? AND s.robot_id=? AND session.robot_id=? AND p.format='hoot'")?;
        let anchors = statement
            .query_map(
                params![directory.to_string_lossy().as_ref(), robot, robot, robot],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut recovered: Option<(String, String)> = None;
        for path in inputs {
            c.check()?;
            let canonical = std::fs::canonicalize(path)?;
            let relative = canonical
                .strip_prefix(directory)
                .map_err(|e| Error::new("invalid_arguments", e))?
                .to_string_lossy();
            let candidates: Vec<_> = anchors.iter().filter(|a| a.0 == relative).collect();
            if candidates.is_empty() {
                continue;
            }
            let fingerprint = fingerprints
                .and_then(|values| values.get(path))
                .cloned()
                .unwrap_or_else(|| review::fingerprint(path, c));
            let (digest, length) = match fingerprint {
                Ok(value) => value,
                Err(error) if matches!(error.code.as_str(), "cancelled" | "timeout") => {
                    return Err(error);
                }
                // The normal per-file importer reports unreadable inputs.
                Err(_) => continue,
            };
            for anchor in candidates
                .into_iter()
                .filter(|a| a.1 == digest && a.2 == length)
            {
                let found = (anchor.3.clone(), anchor.4.clone());
                if recovered.as_ref().is_some_and(|old| old != &found) {
                    return Err(Error::new(
                        "invalid_destination",
                        "Selected run contains committed sources from different recordings; choose a single run boundary",
                    ));
                }
                recovered = Some(found);
            }
        }
        if let Some((recording, session)) = recovered {
            if assignment.label.is_none() && assignment.session != session {
                return Err(Error::new(
                    "invalid_destination",
                    "This run was already partially imported into another session; retry with that session",
                ));
            }
            assignment.recording = recording;
            assignment.session = session;
            assignment.label = None;
        }
        Ok(())
    }
    fn check_loose_destination(
        &self,
        conn: &duckdb::Connection,
        inputs: &[PathBuf],
        robot: &str,
        assignment: &Assignment,
        c: &Control,
    ) -> Result<()> {
        if assignment.label.is_none() {
            return Ok(());
        }
        let mut fingerprints = Vec::new();
        for path in inputs {
            match review::fingerprint(path, c) {
                Ok(value) => fingerprints.push(value),
                Err(error) if matches!(error.code.as_str(), "cancelled" | "timeout") => {
                    return Err(error);
                }
                Err(_) => continue,
            }
        }
        if let Some(error) = loose_create_choice(&conn, robot, fingerprints.into_iter())? {
            return Err(error);
        }
        Ok(())
    }
    pub fn import_with_options_and_progress(
        &self,
        input: &Path,
        robot: &str,
        options: ImportOptions,
        c: &Control,
        progress: impl FnMut(ImportPhase) -> Result<()>,
    ) -> Result<ImportOutcome> {
        self.import_assigned(None, input, robot, options, None, c, progress, None)
    }
    /// Import an uploaded original into the placement a replica chose.
    pub(crate) fn replay_import(
        &self,
        operation: &sync::ImportOperation,
        original: &Path,
        origin: &sync::Origin,
        c: &Control,
    ) -> Result<ImportOutcome> {
        let assignment = Assignment {
            session: operation.session_id.clone(),
            recording: operation.recording_id.clone(),
            label: operation.session_label.clone(),
            run_directory: None,
        };
        let options = ImportOptions {
            allow_additional_robot: operation.allow_additional_robot,
        };
        self.import_assigned(
            None,
            original,
            &operation.robot_id,
            options,
            Some(&assignment),
            c,
            |_| Ok(()),
            Some((operation, origin)),
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn import_assigned(
        &self,
        connection: Option<&duckdb::Connection>,
        input: &Path,
        robot: &str,
        options: ImportOptions,
        assignment: Option<&Assignment>,
        c: &Control,
        mut progress: impl FnMut(ImportPhase) -> Result<()>,
        replay: Option<(&sync::ImportOperation, &sync::Origin)>,
    ) -> Result<ImportOutcome> {
        let mut trace = crate::diagnostics::ImportTrace::new(input);
        let mut field_count = None;
        let result = self.import_assigned_inner(
            connection,
            input,
            robot,
            options,
            assignment,
            c,
            &mut field_count,
            |phase| {
                trace.phase(phase);
                progress(phase)
            },
            replay,
        );
        // A shared operation attachment survives a failed source. Also cover
        // failures while BEGIN/UPDATE is starting, before the inner rollback
        // scope, so the next source cannot inherit an open transaction.
        if result.is_err() {
            if let Some(conn) = connection {
                let _ = conn.execute_batch("ROLLBACK");
            }
        }
        let result = result.map_err(|error| {
            if error.code == "indeterminate" {
                error
            } else {
                c.check().err().unwrap_or(error)
            }
        });
        trace.finish(field_count, &result);
        result
    }
    #[allow(clippy::too_many_arguments)]
    fn import_assigned_inner(
        &self,
        connection: Option<&duckdb::Connection>,
        input: &Path,
        robot: &str,
        options: ImportOptions,
        assignment: Option<&Assignment>,
        c: &Control,
        field_count: &mut Option<usize>,
        mut progress: impl FnMut(ImportPhase) -> Result<()>,
        replay: Option<(&sync::ImportOperation, &sync::Origin)>,
    ) -> Result<ImportOutcome> {
        c.check()?;
        let hoot = match replay {
            Some((operation, _)) => match operation.format.as_str() {
                "hoot" => true,
                "wpilog" => false,
                _ => return Err(Error::new("invalid_arguments", "Unknown log format")),
            },
            None => is_hoot(input),
        };
        if hoot && assignment.is_none() {
            let mut error = Error::new(
                "destination_required",
                "Hoot intake requires an explicit new session or existing session destination",
            );
            error.details = Some(hoot_evidence(input));
            return Err(error);
        }
        let extension = if hoot { "hoot" } else { "wpilog" };
        require_regular_file(input)?;
        // Provenance is text from the machine that chose the file.
        let (original_text, run_text, relative_text) = match replay {
            Some((operation, _)) => (
                operation.original_path.clone(),
                operation.run_directory.clone(),
                operation.relative_path.clone(),
            ),
            None => {
                let original_path = std::fs::canonicalize(input)?;
                let run = assignment.and_then(|a| a.run_directory.as_ref());
                let relative = run
                    .and_then(|run| original_path.strip_prefix(run).ok())
                    .unwrap_or(input);
                (
                    original_path.to_string_lossy().into_owned(),
                    run.map(|p| p.to_string_lossy().into_owned()),
                    relative.to_string_lossy().into_owned(),
                )
            }
        };
        let _life = if connection.is_none() {
            Some(self.lifecycle(c)?)
        } else {
            None
        };
        if !self.root.join("catalog.sqlite").exists() {
            return Err(Error::new(
                "missing_library",
                "Create a robot before import",
            ));
        }
        // Reject incompatible catalogs before copying any input into managed staging.
        let owned = if connection.is_none() {
            Some(self.connect(false, c)?)
        } else {
            None
        };
        let conn = connection.or(owned.as_ref()).unwrap();
        // A batch checks its destination once during preflight.
        if owned.is_some() {
            check_destination(conn, robot, c)?;
        }
        let staging = self
            .root
            .join("staging")
            .join(format!("{}.{extension}", id()));
        let mut original = File::open(input)?;
        let total_bytes = original.metadata()?.len();
        let mut staged = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)?;
        let mut hash = Sha256::new();
        let mut length = 0i64;
        let mut buffer = vec![0u8; 1024 * 1024];
        progress(ImportPhase::Reading)?;
        loop {
            c.check()?;
            let n = original.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            staged.write_all(&buffer[..n])?;
            hash.update(&buffer[..n]);
            length += n as i64;
            progress(ImportPhase::Copying {
                bytes: length as u64,
                total: total_bytes,
            })?;
        }
        staged.sync_all()?;
        drop(staged);
        let digest = format!("{:x}", hash.finalize());
        // The primary source and its fields have stable identities across libraries.
        // Explicit additional assignments need distinct field and alignment identities.
        // Permission is granted per batch, but only a file already in the
        // catalog needs a second assignment. Replay uses the recorded choice.
        let options = if options.allow_additional_robot && replay.is_none() {
            ImportOptions {
                allow_additional_robot: conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM catalog.sources WHERE sha256=?)",
                    [&digest],
                    |row| row.get(0),
                )?,
            }
        } else {
            options
        };
        let file_id = file_id(&digest);
        let recording = assignment.map(|a| a.recording.clone()).unwrap_or_else(|| {
            if options.allow_additional_robot {
                id()
            } else {
                derived_id(&["recording", &file_id])
            }
        });
        let source = if options.allow_additional_robot {
            derived_id(&["assignment", &recording, &digest])
        } else {
            file_id.clone()
        };
        if let Some((operation, _)) = replay {
            if operation.sha256 != digest
                || operation.byte_length != length
                || operation.source_id != source
                || operation.robot_id != robot
            {
                std::fs::remove_file(&staging)?;
                return Err(Error::new(
                    "invalid_arguments",
                    "The uploaded log doesn't match its import",
                ));
            }
        }
        if let Some(outcome) = duplicate_import(&conn, robot, &digest, length, options, assignment)?
        {
            std::fs::remove_file(&staging)?;
            return Ok(outcome);
        }
        let bytes = std::fs::read(&staging)?;
        progress(ImportPhase::Decoding { observations: 0 })?;
        let reader = DataLogReader::new(&bytes);
        let hoot_reader = if hoot {
            Some(hoot_polars::HootReader::with_options(
                &bytes,
                hoot_polars::DecodeOptions {
                    tail_policy: hoot_polars::TailPolicy::Lenient,
                    ..Default::default()
                },
            )?)
        } else {
            None
        };
        let hoot_report = hoot_reader
            .as_ref()
            .map(|reader| reader.infer_schema())
            .transpose()?;
        let prepared_hoot = hoot_reader.as_ref().zip(hoot_report.as_ref());
        let (fields, observations, agreed) =
            prepare_fields(&source, &bytes, prepared_hoot, c, &mut progress)?;
        *field_count = Some(fields.len());
        // DriverStation and FMSInfo may supply complementary identity fields.
        // Use the last recorded value for each authoritative identity field.
        let event = agreed.event.unwrap_or_default();
        let match_number = agreed.number.unwrap_or_default();
        let match_type = agreed.kind.unwrap_or_default();
        progress(ImportPhase::Prepared)?;
        let _writer = self.writer(c)?;
        c.check()?;
        let interrupt = InterruptGuard::start(&conn, c)?;
        if let Some(outcome) = duplicate_import(&conn, robot, &digest, length, options, assignment)?
        {
            std::fs::remove_file(&staging)?;
            return Ok(outcome);
        }
        let relative = format!("originals/{file_id}.{extension}");
        let retained = self.root.join(&relative);
        // A cancelled attempt or a pulled copy may already hold this exact content.
        if retained.exists() {
            if review::fingerprint(&retained, c)? != (digest.clone(), length) {
                std::fs::remove_file(&staging)?;
                return Err(Error::new(
                    "invalid_catalog",
                    format!("{relative} doesn't match its content hash. Restore it from a backup"),
                ));
            }
            std::fs::remove_file(&staging)?;
        } else {
            promote_original(&staging, &retained)?;
        }
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&retained)?
            .sync_all()?;
        #[cfg(unix)]
        File::open(self.root.join("originals"))?.sync_all()?;
        conn.execute_batch(
            "BEGIN; UPDATE catalog.library SET modified_sequence=modified_sequence+1;",
        )?;
        let result = (|| -> Result<()> {
            progress(ImportPhase::Writing)?;
            let session = assignment
                .map(|a| a.session.clone())
                .unwrap_or_else(|| derived_id(&["session", &source]));
            let mut created_label = None;
            let session_exists: i64 = conn.query_row(
                "SELECT count(*) FROM catalog.sessions WHERE id=? AND robot_id=?",
                params![session, robot],
                |r| r.get(0),
            )?;
            if session_exists == 0 {
                if assignment.is_some_and(|a| a.label.is_none()) {
                    return Err(Error::new(
                        "invalid_destination",
                        "Session does not belong to the destination robot",
                    ));
                }
                let label = assignment.and_then(|a| a.label.clone()).unwrap_or_else(|| {
                    input
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                });
                conn.execute("INSERT INTO catalog.sessions SELECT ?,?,?,?,?,?,?,modified_sequence FROM catalog.library",params![session,robot,if match_number>0 && !event.is_empty(){"match"}else{"practice"},event,match_number,match_type,label])?;
                created_label = Some(label);
            }
            let clock = if hoot {
                "Hoot source microseconds; header Unix seconds retained separately"
            } else {
                "WPILog source microseconds"
            };
            conn.execute("INSERT INTO catalog.recordings SELECT ?,?,?,'unknown' WHERE NOT EXISTS (SELECT 1 FROM catalog.recordings WHERE id=?)",params![recording,session,clock,recording])?;
            let decoder = if hoot { HOOT_DECODER } else { DECODER };
            let version = hoot_reader
                .as_ref()
                .map(|r| r.header().compliancy as i64)
                .unwrap_or(reader.get_version() as i64);
            conn.execute(
                "INSERT INTO catalog.files SELECT ?,?,? WHERE NOT EXISTS (SELECT 1 FROM catalog.files WHERE sha256=?)",
                params![digest,length,relative,digest],
            )?;
            conn.execute("INSERT INTO catalog.sources SELECT ?,?,?,?,?,?,?,1,modified_sequence,?,? FROM catalog.library",params![source,robot,recording,digest,original_text,decoder,version,id(),observations])?;
            if (!hoot && version == 256) || (hoot && version == 19) {
                conn.execute("INSERT INTO catalog.session_references SELECT ?,?,'source_reference',1 WHERE NOT EXISTS (SELECT 1 FROM catalog.session_references WHERE session_id=?)", params![session,source,session])?;
            }
            conn.execute_batch("CREATE TABLE IF NOT EXISTS catalog.source_provenance (source_id VARCHAR, robot_id VARCHAR, recording_id VARCHAR, format VARCHAR, run_directory VARCHAR, relative_path VARCHAR, bus VARCHAR, header_json VARCHAR, diagnostics_json VARCHAR)")?;
            let header = hoot_reader
                .as_ref()
                .map(|r| serde_json::to_string(r.header()))
                .transpose()
                .map_err(|e| Error::new("serialization", e))?;
            let diagnostics = hoot_report
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|e| Error::new("serialization", e))?;
            conn.execute(
                "INSERT INTO catalog.source_provenance VALUES (?,?,?,?,?,?,?,?,?)",
                params![
                    source,
                    robot,
                    recording,
                    extension,
                    run_text,
                    relative_text,
                    hoot_reader.as_ref().map(|r| r.header().source.as_str()),
                    header,
                    diagnostics
                ],
            )?;
            conn.execute("UPDATE catalog.sessions SET modified_sequence=(SELECT modified_sequence FROM catalog.library) WHERE id=?", [&session])?;
            progress(ImportPhase::CreatingFields {
                completed: 0,
                total: fields.len() as u64,
            })?;
            // Registry publication is batched; physical schema is independent of field count.
            let columns = signal_registry::resolve(conn, robot, &fields, prepared_hoot, c)?;
            if columns.added.is_empty() {
                super::publication::validate_recorded(conn, robot, c)?;
            }
            let mut registry = conn.appender_to_catalog_and_db("fields", "lake", "catalog")?;
            for (index, f) in fields.iter().enumerate() {
                c.check()?;

                registry.append_row(params![
                    f.id,
                    robot,
                    source,
                    f.entry,
                    f.lifecycle,
                    f.name,
                    f.declared,
                    columns.names[index],
                    f.metadata
                ])?;
                if (index + 1) % 8192 == 0 {
                    progress(ImportPhase::CreatingFields {
                        completed: index as u64 + 1,
                        total: fields.len() as u64,
                    })?;
                }
            }
            registry.flush()?;
            drop(registry);
            progress(ImportPhase::CreatingFields {
                completed: fields.len() as u64,
                total: fields.len() as u64,
            })?;
            super::names::publish_import(conn, robot, &session, &source, &columns.added, c)?;
            #[cfg(test)]
            tests::run_publication_probe(conn, c)?;
            write_telemetry(
                &conn,
                robot,
                &source,
                &bytes,
                prepared_hoot,
                &fields,
                observations as u64,
                c,
                &mut progress,
            )?;
            c.check()?;
            progress(ImportPhase::Aligning)?;
            super::alignment_candidates::recompute_preserving(&conn, &session, c)?;
            if !columns.added.is_empty() {
                super::publication::publish_with_progress(conn, robot, c, |completed, total| {
                    progress(ImportPhase::UpdatingColumns { completed, total })
                })?;
            }
            let local = sync::Origin::local();
            sync::record(
                conn,
                replay.map_or(&local, |(_, origin)| origin),
                &sync::Operation::Import(sync::ImportOperation {
                    robot_id: robot.into(),
                    source_id: source.clone(),
                    sha256: digest.clone(),
                    byte_length: length,
                    format: extension.into(),
                    session_id: session.clone(),
                    recording_id: recording.clone(),
                    session_label: created_label,
                    original_path: original_text.clone(),
                    run_directory: run_text.clone(),
                    relative_path: relative_text.clone(),
                    allow_additional_robot: options.allow_additional_robot,
                }),
            )?;
            progress(ImportPhase::BeforeCommit)?;
            c.check()?;
            Ok(())
        })();
        if let Err(e) = result {
            drop(interrupt);
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
        if let Err(error) = c.check() {
            drop(interrupt);
            let _ = conn.execute_batch("ROLLBACK");
            return Err(error);
        }
        let commit = conn.execute_batch("COMMIT");
        drop(interrupt);
        if commit.is_err() {
            let _ = conn.execute_batch("ROLLBACK");
        }
        drop(owned);
        if let Err(e) = commit {
            self.reconcile_commit(&source, &Error::from(e), &Control::default())?;
        }
        Ok(ImportOutcome {
            status: "imported".into(),
            source_id: source,
            robot_id: robot.into(),
            observations,
        })
    }
    fn reconcile_commit(&self, source: &str, cause: &Error, control: &Control) -> Result<()> {
        let recovered = self.connect(true, control).and_then(|conn| {
            conn.execute_batch("BEGIN")?;
            let robots = conn
                .prepare("SELECT robot_id FROM catalog.sources WHERE id=?")?
                .query_map([source], |row| row.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            if let [robot] = robots.as_slice() {
                super::publication::validate_robot(&conn, robot, control)?;
            }
            Ok(robots.len() as i64)
        });
        match recovered {
            Ok(1) => Ok(()),
            Ok(0) => Err(if cause.code == "disk_full" {
                cause.clone()
            } else {
                Error::new("publication_failed", cause)
            }),
            _ => Err(Error::new(
                "indeterminate",
                format!(
                    "Commit could not be reconciled; retain source {source} and retry import: {cause}"
                ),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportPhase {
    Reading,
    Checking,
    Copying { bytes: u64, total: u64 },
    Decoding { observations: u64 },
    Prepared,
    Writing,
    CreatingFields { completed: u64, total: u64 },
    Buffering { observations: u64, total: u64 },
    WritingRows { completed: u64, total: u64 },
    Flushing,
    Aligning,
    UpdatingColumns { completed: u64, total: u64 },
    BeforeCommit,
    Completed,
    Failed,
    NotAttempted,
}

/// A damaged publication would otherwise fail only after decoding and writing
/// the log. The writer transaction checks it again before publishing.
fn check_destination(conn: &duckdb::Connection, robot: &str, c: &Control) -> Result<()> {
    require_robot(conn, robot)?;
    super::publication::validate_recorded(conn, robot, c)
}

fn require_robot(conn: &duckdb::Connection, robot: &str) -> Result<()> {
    let exists: i64 = conn.query_row(
        "SELECT count(*) FROM catalog.robots WHERE id=?",
        [robot],
        |r| r.get(0),
    )?;
    if exists != 1 {
        return Err(Error::new(
            "missing_entity",
            "Destination robot does not exist; list catalog robots",
        ));
    }
    Ok(())
}

pub(crate) fn file_id(digest: &str) -> String {
    derived_id(&["file", digest])
}

fn duplicate_import(
    conn: &duckdb::Connection,
    robot: &str,
    digest: &str,
    length: i64,
    options: ImportOptions,
    assignment: Option<&Assignment>,
) -> Result<Option<ImportOutcome>> {
    if let Some(assignment) = assignment.filter(|a| a.label.is_none()) {
        let count: i64 = conn.query_row(
            "SELECT count(*) FROM catalog.sessions WHERE id=? AND robot_id=?",
            params![assignment.session, robot],
            |r| r.get(0),
        )?;
        if count != 1 {
            return Err(Error::new(
                "invalid_destination",
                "Session does not belong to the destination robot",
            ));
        }
    }
    require_robot(conn, robot)?;
    let prior = conn.query_row(
            "SELECT id,robot_id,observations FROM catalog.sources JOIN catalog.files USING(sha256) WHERE robot_id=? AND sha256=? AND byte_length=?",
            params![robot, digest, length],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        );
    match prior {
        Ok((id, owner, count)) => {
            return Ok(Some(ImportOutcome {
                status: "duplicate_skipped".into(),
                source_id: id,
                robot_id: owner,
                observations: count,
            }));
        }
        Err(duckdb::Error::QueryReturnedNoRows) => {}
        Err(e) => return Err(e.into()),
    }
    if !options.allow_additional_robot {
        let mut statement = conn.prepare(
                "SELECT id,robot_id FROM catalog.sources JOIN catalog.files USING(sha256) WHERE sha256=? AND byte_length=? ORDER BY robot_id,id",
            )?;
        let owners = statement.query_map(params![digest, length], |row| {
                Ok(serde_json::json!({"source_id": row.get::<_, String>(0)?, "robot_id": row.get::<_, String>(1)?}))
            })?.collect::<std::result::Result<Vec<_>, _>>()?;
        if !owners.is_empty() {
            let mut error = Error::new(
                "required_choice",
                "Identical content belongs to another robot; explicitly allow an additional robot to import it without changing existing assignments",
            );
            error.details =
                Some(serde_json::json!({"destination_robot_id": robot, "owners": owners}));
            return Err(error);
        }
    }
    Ok(None)
}

fn promote_original(from: &Path, to: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let source: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
        let destination: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
        // Both nul-terminated paths live through the call. WRITE_THROUGH waits for
        // the filesystem move to reach storage before publishing catalog references.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                windows_sys::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    #[cfg(not(windows))]
    std::fs::rename(from, to)?;
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/common/fixture.rs"]
mod test_fixture;
#[cfg(test)]
mod tests {
    use super::*;
    type SqlProbe = Box<dyn FnOnce(&duckdb::Connection, &Control) -> Result<()>>;
    thread_local! {
        static PUBLICATION_PROBE:std::cell::RefCell<Option<SqlProbe>>=const { std::cell::RefCell::new(None) };
    }
    pub(super) fn run_publication_probe(conn: &duckdb::Connection, c: &Control) -> Result<()> {
        let probe = PUBLICATION_PROBE.with(|probe| probe.borrow_mut().take());
        if let Some(probe) = probe {
            probe(conn, c)?;
        }
        Ok(())
    }
    #[test]
    fn active_import_sql_interrupts_and_releases_locks_within_one_second() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let fresh = Control::default();
        let robot = library
            .create_robot("SQL cancellation", 2026, None, &fresh)
            .unwrap();
        let input = dir.path().join("cancel.wpilog");
        test_fixture::fixture(&input, false);
        let observed = std::sync::Arc::new(std::sync::Mutex::new(None));
        let evidence = observed.clone();
        PUBLICATION_PROBE.with(|probe| {
            *probe.borrow_mut() = Some(Box::new(move |conn, c| {
                // This executes inside the production source publication transaction
                // and under its real InterruptGuard, not a progress-check cancellation.
                let cancel = c.clone();
                let worker = std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(20));
                    let at = Instant::now();
                    cancel.cancel();
                    at
                });
                // Bounded, streaming CPU work; no large fixture or allocation.
                let result = conn.query_row(
                    "SELECT sum(i::HUGEINT) FROM range(1000000000) t(i)",
                    [],
                    |r| r.get::<_, duckdb::types::Value>(0),
                );
                let cancelled_at = worker.join().unwrap();
                let error = result.expect_err("Native SQL must be interrupted before completing");
                assert!(
                    error.to_string().to_ascii_lowercase().contains("interrupt"),
                    "{error}"
                );
                *evidence.lock().unwrap() = Some(cancelled_at);
                Err(error.into())
            }))
        });
        let control = Control::new(Duration::from_secs(10));
        assert_eq!(
            library.import(&input, &robot, &control).unwrap_err().code,
            "cancelled"
        );
        let cancelled_at = observed.lock().unwrap().unwrap();
        assert!(
            cancelled_at.elapsed() < Duration::from_secs(1),
            "SQL worker/lock stop took {:?}",
            cancelled_at.elapsed()
        );
        let reopened = Library::open(dir.path()).unwrap();
        {
            let _life = reopened.lifecycle(&fresh).unwrap();
            let _writer = reopened.writer(&fresh).unwrap();
        }
        assert!(
            cancelled_at.elapsed() < Duration::from_secs(1),
            "Lock reacquisition took {:?}",
            cancelled_at.elapsed()
        );
        assert!(
            reopened
                .discover("sources", None, &fresh)
                .unwrap()
                .rows
                .is_empty()
        );
        assert_eq!(
            reopened.import(&input, &robot, &fresh).unwrap().status,
            "imported"
        );
    }
    #[test]
    fn committed_small_import_preserves_native_bits_lists_and_empty_values() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let c = Control::default();
        let robot = library.create_robot("Exact", 2026, None, &c).unwrap();
        let path = dir.path().join("exact.wpilog");
        test_fixture::metadata_fixture(
            &path,
            &[
                (
                    "integer",
                    "int64",
                    9007199254740993i64.to_le_bytes().to_vec(),
                ),
                ("float", "float", 0x7fc00042u32.to_le_bytes().to_vec()),
                (
                    "double",
                    "double",
                    0x7ff8000000000042u64.to_le_bytes().to_vec(),
                ),
                (
                    "floats",
                    "float[]",
                    [(-0.0f32).to_le_bytes(), 0x7fc00042u32.to_le_bytes()].concat(),
                ),
                (
                    "doubles",
                    "double[]",
                    [(-0.0f64).to_le_bytes(), 0x7ff8000000000042u64.to_le_bytes()].concat(),
                ),
                ("empty", "int64[]", vec![]),
                ("string", "string", vec![]),
            ],
        );
        let outcome = library.import(&path, &robot, &c).unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            std::fs::read(
                library
                    .root
                    .join(format!("originals/{}.wpilog", outcome.source_id))
            )
            .unwrap()
        );
        let conn = library.connect(true, &c).unwrap();
        let read = |column: &str, name: &str| -> Value {
            conn.query_row(&format!("SELECT t.{column} FROM telemetry.robot_{robot} t JOIN catalog.fields f ON f.id=t.field_id WHERE f.name=?"),[name],|r|r.get(0)).unwrap()
        };
        assert!(matches!(
            read("value_bigint", "integer"),
            Value::BigInt(9007199254740993)
        ));
        assert!(matches!(read("value_float","float"),Value::Float(v) if v.to_bits()==0x7fc00042));
        assert!(
            matches!(read("value_double","double"),Value::Double(v) if v.to_bits()==0x7ff8000000000042)
        );
        assert!(
            matches!(read("value_float_list","floats"),Value::List(v) if matches!(v.as_slice(),[Value::Float(a),Value::Float(b)] if a.to_bits()==0x80000000 && b.to_bits()==0x7fc00042))
        );
        assert!(
            matches!(read("value_double_list","doubles"),Value::List(v) if matches!(v.as_slice(),[Value::Double(a),Value::Double(b)] if a.to_bits()==0x8000000000000000 && b.to_bits()==0x7ff8000000000042))
        );
        assert!(matches!(read("value_bigint_list","empty"),Value::List(v) if v.is_empty()));
        assert!(matches!(read("value_varchar","string"),Value::Text(v) if v.is_empty()));
        drop(conn);
        library.regenerate(&outcome.source_id, &c).unwrap();
        let archive = tempfile::tempdir().unwrap();
        let backup = archive.path().join("backup");
        library.backup(&backup, &c).unwrap();
        let restored = Library::restore(&backup, archive.path().join("restored"), &c).unwrap();
        let restored = Library::open(restored.path).unwrap();
        for library in [&library, &restored] {
            let conn = library.connect(true, &c).unwrap();
            let scalar:f64=conn.query_row(&format!("SELECT value_double FROM telemetry.robot_{robot} t JOIN catalog.fields f ON f.id=t.field_id WHERE f.name='double'"),[],|r|r.get(0)).unwrap();
            assert_eq!(scalar.to_bits(), 0x7ff8000000000042);
            let list:Value=conn.query_row(&format!("SELECT value_float_list FROM telemetry.robot_{robot} t JOIN catalog.fields f ON f.id=t.field_id WHERE f.name='floats'"),[],|r|r.get(0)).unwrap();
            assert!(
                matches!(list,Value::List(v) if matches!(v.as_slice(),[Value::Float(a),Value::Float(b)] if a.to_bits()==0x80000000 && b.to_bits()==0x7fc00042))
            );
        }
    }
    #[test]
    fn duplicate_skips_decode_and_cancelled_publication_can_retry() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let c = Control::default();
        let robot = library.create_robot("Test", 2026, None, &c).unwrap();
        let input = dir.path().join("test.wpilog");
        test_fixture::fixture(&input, false);
        let cancelled = Control::default();
        let error = library
            .import_with_progress(&input, &robot, &cancelled, |phase| {
                if matches!(phase, ImportPhase::BeforeCommit) {
                    cancelled.cancel();
                }
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.code, "cancelled");
        assert!(
            library
                .discover("sources", None, &c)
                .unwrap()
                .rows
                .is_empty()
        );
        library.import(&input, &robot, &c).unwrap();
        let result = library
            .import_with_progress(&input, &robot, &c, |phase| {
                assert!(!matches!(
                    phase,
                    ImportPhase::Decoding { .. } | ImportPhase::Prepared | ImportPhase::Writing
                ));
                Ok(())
            })
            .unwrap();
        assert_eq!(result.status, "duplicate_skipped");
        assert_eq!(library.discover("sources", None, &c).unwrap().rows.len(), 1);
    }
    #[test]
    fn same_schema_import_rejects_a_missing_view_and_rolls_back() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let c = Control::default();
        let robot = library.create_robot("Test", 2026, None, &c).unwrap();
        let path = dir.path().join("first.wpilog");
        test_fixture::metadata_fixture(&path, &[("speed", "int64", 1i64.to_le_bytes().to_vec())]);
        library.import(&path, &robot, &c).unwrap();
        library
            .connect(false, &c)
            .unwrap()
            .execute_batch("DROP VIEW observations.test")
            .unwrap();
        let next = dir.path().join("second.wpilog");
        test_fixture::metadata_fixture(&next, &[("speed", "int64", 2i64.to_le_bytes().to_vec())]);
        assert_eq!(
            library.import(&next, &robot, &c).unwrap_err().code,
            "publication_incompatible"
        );
        let conn = library.connect(false, &c).unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM catalog.sources", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    #[test]
    fn new_column_import_rejects_a_missing_view_before_reading_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let c = Control::default();
        let robot = library.create_robot("Test", 2026, None, &c).unwrap();
        let path = dir.path().join("first.wpilog");
        test_fixture::metadata_fixture(&path, &[("speed", "int64", 1i64.to_le_bytes().to_vec())]);
        library.import(&path, &robot, &c).unwrap();
        library
            .connect(false, &c)
            .unwrap()
            .execute_batch("DROP VIEW observations.test")
            .unwrap();
        let next = dir.path().join("second.wpilog");
        test_fixture::metadata_fixture(
            &next,
            &[("heading", "double", 2f64.to_le_bytes().to_vec())],
        );
        let error = library
            .import_with_progress(&next, &robot, &c, |phase| {
                assert!(
                    !matches!(
                        phase,
                        ImportPhase::Copying { .. } | ImportPhase::Decoding { .. }
                    ),
                    "{phase:?}"
                );
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.code, "publication_incompatible");
        assert_eq!(
            std::fs::read_dir(dir.path().join("staging"))
                .unwrap()
                .count(),
            0
        );
    }
    #[test]
    fn import_rejects_an_invalid_reference_in_an_unrelated_session() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let c = Control::default();
        let robot = library.create_robot("Test", 2026, None, &c).unwrap();
        library.create_robot("Other", 2026, None, &c).unwrap();
        library
            .connect(false, &c)
            .unwrap()
            .execute_batch("INSERT INTO catalog.session_references VALUES ('missing','missing','source_reference',1)")
            .unwrap();
        let path = dir.path().join("first.wpilog");
        test_fixture::metadata_fixture(&path, &[("speed", "int64", 1i64.to_le_bytes().to_vec())]);
        assert_eq!(
            library.import(&path, &robot, &c).unwrap_err().code,
            "invalid_catalog"
        );
    }
    #[test]
    fn publication_rechecks_competing_commit_on_same_attachment() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let c = Control::default();
        let robot = library.create_robot("Race", 2026, None, &c).unwrap();
        let input = dir.path().join("race.wpilog");
        test_fixture::fixture(&input, false);
        let outcome = library
            .import_with_progress(&input, &robot, &c, |phase| {
                if matches!(phase, ImportPhase::Prepared) {
                    assert_eq!(library.import(&input, &robot, &c)?.status, "imported");
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(outcome.status, "duplicate_skipped");
        assert_eq!(library.discover("sources", None, &c).unwrap().rows.len(), 1);
    }
    #[test]
    fn selected_and_reviewed_batches_recheck_competing_commits_between_sources() {
        for reviewed in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let library = Library::open(dir.path()).unwrap();
            let c = Control::default();
            let robot = library.create_robot("Selected", 2026, None, &c).unwrap();
            let seed = dir.path().join("seed.wpilog");
            test_fixture::metadata_fixture(
                &seed,
                &[("seed", "int64", 1i64.to_le_bytes().to_vec())],
            );
            library.import(&seed, &robot, &c).unwrap();
            let session = library.discover("sessions", Some(&robot), &c).unwrap().rows[0][0]
                .as_str()
                .unwrap()
                .to_owned();
            let first = dir.path().join("first.wpilog");
            let second = dir.path().join("second.wpilog");
            test_fixture::fixture(&first, false);
            test_fixture::fixture(&second, true);
            let paths = vec![first.clone(), second];
            let destination = ImportDestination::AttachSession {
                session_id: session,
            };
            let mut raced = false;
            let progress = |index, phase| {
                if index == 0 && matches!(phase, ImportPhase::Prepared) && !raced {
                    raced = true;
                    assert_eq!(library.import(&first, &robot, &c)?.status, "imported");
                }
                Ok(())
            };
            let batch = if reviewed {
                library.execute_reviewed_batch_with_progress(
                    &review::ImportBatchRequest {
                        groups: vec![review::ImportGroupRequest {
                            inputs: paths,
                            robot_id: robot.clone(),
                            destination: Some(destination),
                            ..Default::default()
                        }],
                    },
                    &c,
                    progress,
                )
            } else {
                library
                    .import_selection_with_progress(
                        &paths,
                        &robot,
                        ImportOptions::default(),
                        &ImportSelection {
                            destination,
                            run_directory: None,
                        },
                        &c,
                        progress,
                    )
                    .unwrap()
            };
            assert!(raced);
            assert!(batch.complete, "{batch:?}");
            assert!(
                matches!(&batch.files[0].outcome,ImportFileOutcome::Completed{data} if data.status=="duplicate_skipped")
            );
            assert!(
                matches!(&batch.files[1].outcome,ImportFileOutcome::Completed{data} if data.status=="imported")
            );
            assert_eq!(library.discover("sources", None, &c).unwrap().rows.len(), 3);
        }
    }
    #[test]
    fn run_traversal_cancellation_retains_discovered_members() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["a.hoot", "b.hoot"] {
            std::fs::write(temp.path().join(name), b"small").unwrap();
        }
        let c = Control::default();
        let mut files = Vec::new();
        let error = collect_run_files(temp.path(), &c, &mut files, &mut |_| {
            c.cancel();
            Ok(())
        })
        .unwrap_err();
        assert_eq!(error.code, "cancelled");
        assert_eq!(files.len(), 1);
        assert!(files[0].is_file());
        let mut undiscovered = Vec::new();
        assert_eq!(
            collect_run_files(temp.path(), &c, &mut undiscovered, &mut |_| Ok(()))
                .unwrap_err()
                .code,
            "cancelled"
        );
        assert!(undiscovered.is_empty());
    }
    #[test]
    fn nonregular_inputs_are_rejected_before_content_reads() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("directory.hoot");
        std::fs::create_dir(&path).unwrap();
        assert_eq!(
            review::fingerprint(&path, &Control::default())
                .unwrap_err()
                .code,
            "invalid_arguments"
        );
        assert_eq!(
            hoot_evidence(&path)["header_error"]["code"],
            "invalid_arguments"
        );
    }
    #[test]
    #[cfg(any(unix, windows))]
    fn batch_serialization_preserves_outcomes_for_non_unicode_paths() {
        let path = |invalid| {
            #[cfg(windows)]
            {
                use std::os::windows::ffi::OsStringExt;
                PathBuf::from(std::ffi::OsString::from_wide(&[invalid]))
            }
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStringExt;
                PathBuf::from(std::ffi::OsString::from_vec(vec![invalid as u8]))
            }
        };
        #[cfg(windows)]
        let paths = [path(0xd800), path(0xd801), path(0xd802)];
        #[cfg(unix)]
        let paths = [path(0x80), path(0x81), path(0x82)];
        assert!(paths.iter().all(|path| path.to_str().is_none()));
        assert_ne!(paths[0], paths[1]);
        // Lossy labels can collide; the ordered array must retain each outcome.
        assert_eq!(
            paths[0].display().to_string(),
            paths[1].display().to_string()
        );
        let outcomes = [
            ImportFileOutcome::Completed {
                data: ImportOutcome {
                    status: "imported".into(),
                    source_id: "committed-source".into(),
                    robot_id: "robot".into(),
                    observations: 6,
                },
            },
            ImportFileOutcome::Failed {
                error: Error::new("io", "unavailable"),
            },
            ImportFileOutcome::NotAttempted {
                error: Error::new("cancelled", "cancelled"),
            },
        ];
        let batch = ImportBatchOutcome {
            complete: false,
            files: paths
                .into_iter()
                .zip(outcomes)
                .map(|(path, outcome)| ImportFileResult { path, outcome })
                .collect(),
        };
        let value = serde_json::to_value(batch).unwrap();
        let files = value["files"].as_array().unwrap();
        assert_eq!(files.len(), 3);
        assert_eq!(files[0]["status"], "completed");
        assert_eq!(files[0]["data"]["source_id"], "committed-source");
        assert_eq!(files[1]["status"], "failed");
        assert_eq!(files[1]["error"]["code"], "io");
        assert_eq!(files[2]["status"], "not_attempted");
        assert_eq!(files[2]["error"]["code"], "cancelled");
        assert!(files.iter().all(|file| file["path"] == "\u{fffd}"));
    }
    #[test]
    fn uncertain_commit_reconciles_durable_source_identity() {
        let temp = tempfile::tempdir().unwrap();
        let library = Library::open(temp.path()).unwrap();
        let c = Control::default();
        let robot = library.create_robot("Reconcile", 2026, None, &c).unwrap();
        let input = temp.path().join("input.wpilog");
        test_fixture::fixture(&input, false);
        let imported = library.import(&input, &robot, &c).unwrap();
        library
            .reconcile_commit(
                &imported.source_id,
                &Error::new("database", "lost acknowledgement"),
                &c,
            )
            .unwrap();
        assert_eq!(
            library
                .reconcile_commit(&id(), &Error::new("database", "lost acknowledgement"), &c)
                .unwrap_err()
                .code,
            "publication_failed"
        );
        // Source membership alone is insufficient: damaged SQL and discovery
        // must never turn a lost acknowledgement into reported success.
        for damage in [
            format!(
                "UPDATE catalog.raw_publications SET generator_version=999 WHERE robot_id='{robot}'"
            ),
            format!("CREATE OR REPLACE VIEW raw.robot_{robot} AS SELECT 1 AS damaged"),
            format!("DELETE FROM catalog.published_columns WHERE robot_id='{robot}'"),
        ] {
            let conn = library.connect(false, &c).unwrap();
            conn.execute_batch("BEGIN").unwrap();
            super::super::publication::rebuild_robot(&conn, &robot, &c).unwrap();
            conn.execute_batch("COMMIT").unwrap();
            conn.execute_batch(&damage).unwrap();
            drop(conn);
            assert_eq!(
                library
                    .reconcile_commit(
                        &imported.source_id,
                        &Error::new("database", "lost acknowledgement"),
                        &c
                    )
                    .unwrap_err()
                    .code,
                "indeterminate"
            );
        }
        // A different root with an unreadable catalog cannot prove either outcome.
        let unavailable = tempfile::tempdir().unwrap();
        let library = Library::open(unavailable.path()).unwrap();
        std::fs::write(unavailable.path().join("catalog.sqlite"), b"not a catalog").unwrap();
        assert_eq!(
            library
                .reconcile_commit(
                    &imported.source_id,
                    &Error::new("database", "lost acknowledgement"),
                    &c
                )
                .unwrap_err()
                .code,
            "indeterminate"
        );
    }
}

type PreparedHoot<'reader, 'bytes> = Option<(
    &'reader hoot_polars::HootReader<'bytes>,
    &'reader hoot_polars::SchemaReport,
)>;

fn prepare_fields(
    source: &str,
    bytes: &[u8],
    hoot: PreparedHoot<'_, '_>,
    c: &Control,
    progress: &mut impl FnMut(ImportPhase) -> Result<()>,
) -> Result<(Vec<Field>, i64, MatchIdentity)> {
    let reader = DataLogReader::new(bytes);
    let mut fields = Vec::<Field>::new();
    let mut active = HashMap::new();
    let mut observations = 0i64;
    let mut agreed = MatchIdentity::default();
    if let Some((reader, report)) = hoot {
        for (index, signal) in report.schema.signals().enumerate() {
            fields.push(Field {
                id: derived_id(&["field", source, &index.to_string()]),
                entry: signal.raw_id,
                lifecycle: index as i64,
                name: signal.name.clone(),
                declared: signal.original_type.clone(),
                metadata: serde_json::to_string(signal)
                    .map_err(|e| Error::new("serialization", e))?,
                sql_type: sql_type(&signal.original_type),
            });
        }
        for update in reader.updates(&report.schema) {
            c.check()?;
            update?;
            observations += 1;
            if observations % 8192 == 0 {
                progress(ImportPhase::Decoding {
                    observations: observations as u64,
                })?;
            }
        }
    } else {
        for item in reader.records()? {
            c.check()?;
            let record = item?;
            if record.is_start() {
                let s = record.get_start_data()?;
                let index = fields.len();
                fields.push(Field {
                    id: derived_id(&["field", source, &index.to_string()]),
                    entry: s.entry,
                    lifecycle: index as i64,
                    name: s.name,
                    declared: s.type_name.clone(),
                    metadata: s.metadata,
                    sql_type: sql_type(&s.type_name),
                });
                active.insert(s.entry, index);
            } else if record.is_finish() {
                active.remove(&record.get_finish_entry()?);
            } else if !record.is_control() {
                let f = &fields[*active.get(&record.entry).ok_or_else(|| {
                    Error::new(
                        "decode",
                        format!("Observation references inactive entry {}", record.entry),
                    )
                })?];
                let value = decode_value(&record, &f.declared)?;
                i64::try_from(record.timestamp)
                    .map_err(|_| Error::new("decode", "Timestamp exceeds signed microseconds"))?;
                if let Some(topic) = metadata_topic(&f.name) {
                    match (topic, &value) {
                        ("EventName", Value::Text(v)) => agreed.event = Some(v.clone()),
                        ("MatchNumber", Value::BigInt(v)) => agreed.number = Some(*v),
                        ("MatchType", Value::BigInt(v)) => agreed.kind = Some(*v),
                        _ => {}
                    }
                }
                observations += 1;
                if observations % 8192 == 0 {
                    progress(ImportPhase::Decoding {
                        observations: observations as u64,
                    })?;
                }
            }
        }
    }
    progress(ImportPhase::Decoding {
        observations: observations as u64,
    })?;
    Ok((fields, observations, agreed))
}

fn write_telemetry(
    conn: &duckdb::Connection,
    robot: &str,
    source: &str,
    bytes: &[u8],
    hoot: PreparedHoot<'_, '_>,
    fields: &[Field],
    observations: u64,
    c: &Control,
    progress: &mut impl FnMut(ImportPhase) -> Result<()>,
) -> Result<()> {
    let mut written = 0;
    progress(ImportPhase::WritingRows {
        completed: written,
        total: observations,
    })?;
    let reader = DataLogReader::new(bytes);
    let table = format!("robot_{robot}");
    // SQLite inlining normalizes NaN payloads (including list elements). Keep
    // native values in Parquet even for small publications and regeneration.
    conn.execute_batch(&format!("CALL lake.set_option('data_inlining_row_limit', 0, schema => 'telemetry', table_name => {})", literal(&table)))?;
    let mut writer = observations::Writer::new(conn, &table, source, fields)?;
    let mut controls = conn.appender_to_catalog_and_db("controls", "lake", "catalog")?;
    let mut active = HashMap::new();
    let mut field_index = 0;
    let mut sequence = 0i64;
    if let Some((reader, report)) = hoot {
        let indices: HashMap<_, _> = fields
            .iter()
            .enumerate()
            .map(|(index, f)| (f.entry, index))
            .collect();
        for (sequence, update) in reader.updates(&report.schema).enumerate() {
            c.check()?;
            let update = update?;
            let index = indices[&update.raw_id];
            let count = writer.push(
                index,
                sequence as i64,
                update.timestamp_us,
                hoot_value(update.value),
                c,
            )?;
            written += count;
            if count > 0 {
                progress(ImportPhase::WritingRows {
                    completed: written,
                    total: observations,
                })?;
            }
            if (sequence + 1) % 8192 == 0 {
                progress(ImportPhase::Buffering {
                    observations: sequence as u64 + 1,
                    total: observations,
                })?;
            }
        }
    } else {
        for (record_sequence, item) in reader.records()?.enumerate() {
            c.check()?;
            let record = item?;
            let time = i64::try_from(record.timestamp)
                .map_err(|_| Error::new("decode", "Timestamp exceeds signed microseconds"))?;
            if record.is_control() {
                controls.append_row(params![source, record_sequence as i64, time, record.data])?;
                if record.is_start() {
                    active.insert(record.get_start_data()?.entry, field_index);
                    field_index += 1;
                } else if record.is_finish() {
                    active.remove(&record.get_finish_entry()?);
                }
            } else {
                let index = active[&record.entry];
                let count = writer.push(
                    index,
                    sequence,
                    time,
                    decode_value(&record, &fields[index].declared)?,
                    c,
                )?;
                written += count;
                if count > 0 {
                    progress(ImportPhase::WritingRows {
                        completed: written,
                        total: observations,
                    })?;
                }
                sequence += 1;
                if sequence % 8192 == 0 {
                    progress(ImportPhase::Buffering {
                        observations: sequence as u64,
                        total: observations,
                    })?;
                }
            }
        }
    }
    written += writer.flush(c)?;
    if written != observations {
        return Err(Error::new(
            "observation_count",
            "Decoded observation count changed; source was not published",
        ));
    }
    progress(ImportPhase::WritingRows {
        completed: written,
        total: observations,
    })?;
    progress(ImportPhase::Flushing)?;
    writer.finish(c)?;
    crate::diagnostics::observation_writer(
        source,
        writer.metrics.batches,
        writer.metrics.peak_reserved_bytes,
        writer.metrics.peak_arrow_bytes,
        writer.metrics.oversized_observations,
    );
    drop(writer);
    controls.flush()?;
    drop(controls);
    Ok(())
}
