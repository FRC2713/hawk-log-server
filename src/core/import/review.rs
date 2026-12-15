//! A nonpublishing review shared by desktop and headless batch clients.
use super::*;
use serde::Deserialize;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportBatchRequest {
    pub groups: Vec<ImportGroupRequest>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ImportGroupRequest {
    #[serde(with = "native_paths")]
    pub inputs: Vec<PathBuf>,
    #[serde(with = "native_paths::optional")]
    pub run_directory: Option<PathBuf>,
    /// True once declared run membership has been inspected, even when empty.
    pub run_expanded: bool,
    pub robot_id: String,
    pub destination: Option<ImportDestination>,
    /// Permission is bound to the robot reviewed by the user.
    pub allow_additional_robot_for: Option<String>,
    pub excluded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    Ready,
    Decision,
    Excluded,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportFileReview {
    #[serde(serialize_with = "serialize_path_display")]
    pub path: PathBuf,
    pub owners: Vec<String>,
    pub duplicate: bool,
    pub evidence: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportGroupReview {
    pub request: ImportGroupRequest,
    pub state: ReviewState,
    pub files: Vec<ImportFileReview>,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportBatchReview {
    pub groups: Vec<ImportGroupReview>,
}

/// Reusable evidence for preview only. Execution always uses a fresh cache.
#[derive(Debug, Default)]
pub struct PreviewInspection {
    fingerprints: HashMap<PathBuf, Result<(String, i64)>>,
    evidence: HashMap<PathBuf, serde_json::Value>,
    stamps: HashMap<PathBuf, (u64, std::time::SystemTime)>,
}

fn stops(error: &Error) -> bool {
    matches!(
        error.code.as_str(),
        "cancelled" | "timeout" | "disk_full" | "indeterminate"
    )
}

pub(crate) fn fingerprint(path: &Path, c: &Control) -> Result<(String, i64)> {
    c.check()?;
    require_regular_file(path)?;
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut length = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        c.check()?;
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        length += n as i64;
    }
    Ok((format!("{:x}", hash.finalize()), length))
}

// Freeze membership before content reads so cancellation cannot erase discovered files.
fn expand_request(
    request: &ImportBatchRequest,
    c: &Control,
) -> (ImportBatchRequest, Option<Error>) {
    let mut expanded = request.clone();
    for group in &mut expanded.groups {
        if !group.excluded && !group.run_expanded && group.inputs.is_empty() {
            if let Some(directory) = &group.run_directory {
                let result = collect_run_files(directory, c, &mut group.inputs, &mut |_| Ok(()));
                group.inputs.sort();
                if let Err(error) = result {
                    if stops(&error) {
                        return (expanded, Some(error));
                    }
                    // A partial traversal is not a complete executable selection.
                    group.inputs.clear();
                } else {
                    group.run_expanded = true;
                }
            }
        }
    }
    (expanded, None)
}

impl Library {
    /// Reads evidence and ownership without importing or creating any entities.
    pub fn review_batch(
        &self,
        request: &ImportBatchRequest,
        c: &Control,
    ) -> Result<ImportBatchReview> {
        self.review_batch_cached(request, c, &mut PreviewInspection::default())
    }

    /// Rechecks destinations and ownership using previously inspected file bytes.
    /// Discard this cache when inputs change or the user requests a recheck.
    pub fn review_batch_cached(
        &self,
        request: &ImportBatchRequest,
        c: &Control,
        inspection: &mut PreviewInspection,
    ) -> Result<ImportBatchReview> {
        let (request, error) = expand_request(request, c);
        if let Some(error) = error {
            return Err(error);
        }
        let _life = self.lifecycle(c)?;
        let conn = self.connect(true, c)?;
        self.review_expanded_batch(&conn, &request, c, inspection)
    }

    fn review_expanded_batch(
        &self,
        conn: &duckdb::Connection,
        request: &ImportBatchRequest,
        c: &Control,
        inspection: &mut PreviewInspection,
    ) -> Result<ImportBatchReview> {
        if request.groups.is_empty()
            || request
                .groups
                .iter()
                .any(|g| g.inputs.is_empty() && g.run_directory.is_none())
        {
            return Err(Error::new(
                "invalid_arguments",
                "Every batch must contain nonempty input groups",
            ));
        }
        let mut owner_query = conn.prepare("SELECT DISTINCT robot_id FROM catalog.sources JOIN catalog.files USING(sha256) WHERE sha256=? AND byte_length=? ORDER BY robot_id")?;
        // Cache fingerprints once and include pending destinations in ownership review.
        // Exclusions never open content, even when another entry is unreadable.
        let fingerprints = &mut inspection.fingerprints;
        for group in request.groups.iter().filter(|g| !g.excluded) {
            for path in &group.inputs {
                if !is_hoot(path)
                    && !path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("wpilog"))
                {
                    continue;
                }
                let stamp = std::fs::metadata(path)
                    .ok()
                    .and_then(|m| m.modified().ok().map(|modified| (m.len(), modified)));
                if stamp.is_none() || inspection.stamps.get(path) != stamp.as_ref() {
                    fingerprints.remove(path);
                    inspection.evidence.remove(path);
                }
                if let Some(stamp) = stamp {
                    inspection.stamps.insert(path.clone(), stamp);
                }
                let value = fingerprints
                    .entry(path.clone())
                    .or_insert_with(|| fingerprint(path, c));
                match value {
                    Ok(_) => {}
                    Err(error) if stops(error) => {
                        let error = error.clone();
                        fingerprints.remove(path);
                        return Err(error);
                    }
                    Err(_) => {}
                }
            }
        }
        let mut groups = Vec::with_capacity(request.groups.len());
        for original in &request.groups {
            c.check()?;
            let request = original.clone();
            if request.excluded {
                let files = request
                    .inputs
                    .iter()
                    .map(|path| ImportFileReview {
                        path: path.clone(),
                        owners: Vec::new(),
                        duplicate: false,
                        evidence: None,
                    })
                    .collect();
                groups.push(ImportGroupReview {
                    request,
                    state: ReviewState::Excluded,
                    files,
                    reasons: Vec::new(),
                });
                continue;
            }
            let mut reasons = Vec::new();
            let mut unavailable = false;
            if let Some(directory) = &request.run_directory {
                if request.inputs.is_empty() {
                    unavailable = true;
                    reasons.push("This folder is unavailable or has no Hoot logs".into());
                }
                if let Ok(root) = std::fs::canonicalize(directory) {
                    if !root.is_dir()
                        || request.inputs.iter().any(|p| {
                            !is_hoot(p)
                                || std::fs::canonicalize(p).is_ok_and(|p| !p.starts_with(&root))
                        })
                    {
                        unavailable = true;
                        reasons.push("Choose Hoot logs inside this run folder".into());
                    }
                } else {
                    unavailable = true;
                    reasons.push("Run directory is unavailable".into());
                }
            }
            if request.inputs.is_empty() {
                unavailable = true;
                reasons.push("No files selected".into());
            }
            let robot_exists: i64 = conn.query_row(
                "SELECT count(*) FROM catalog.robots WHERE id=?",
                [&request.robot_id],
                |r| r.get(0),
            )?;
            if robot_exists != 1 {
                reasons.push("Choose a robot".into());
            }
            match &request.destination {
                Some(ImportDestination::CreateSession { label }) if label.trim().is_empty() => {
                    reasons.push("Enter a session name".into())
                }
                Some(ImportDestination::AttachSession { session_id }) => {
                    let exists: i64 = conn.query_row(
                        "SELECT count(*) FROM catalog.sessions WHERE id=? AND robot_id=?",
                        params![session_id, request.robot_id],
                        |r| r.get(0),
                    )?;
                    if exists != 1 {
                        reasons.push("Choose a session for this robot".into());
                    }
                }
                None if request.inputs.iter().any(|p| is_hoot(p)) => {
                    reasons.push("Choose a new or existing session".into())
                }
                _ => {}
            }
            let mut files = Vec::new();
            for path in &request.inputs {
                let mut owners = Vec::new();
                let mut duplicate = false;
                if !is_hoot(path)
                    && !path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("wpilog"))
                {
                    unavailable = true;
                    reasons.push(format!("Unsupported input: {}", path.display()));
                } else {
                    match fingerprints
                        .get(path)
                        .expect("supported file fingerprinted")
                    {
                        Ok((digest, length)) => {
                            owners = owner_query
                                .query_map(params![digest, length], |r| r.get(0))?
                                .collect::<std::result::Result<Vec<String>, _>>()?;
                            duplicate = owners.contains(&request.robot_id);
                        }
                        Err(error) if stops(error) => return Err(error.clone()),
                        Err(error) => {
                            unavailable = true;
                            reasons.push(format!("{}: {error}", path.display()));
                        }
                    }
                }
                if !duplicate
                    && !owners.is_empty()
                    && request.allow_additional_robot_for.as_ref() != Some(&request.robot_id)
                {
                    reasons.push(format!("{}: Already imported for another robot. Allow importing to this robot too.", path.display()));
                }
                files.push(ImportFileReview {
                    path: path.clone(),
                    owners,
                    duplicate,
                    evidence: is_hoot(path).then(|| {
                        inspection
                            .evidence
                            .entry(path.clone())
                            .or_insert_with(|| hoot_evidence(path))
                            .clone()
                    }),
                });
            }
            if !unavailable
                && request.run_directory.is_none()
                && matches!(
                    request.destination,
                    Some(ImportDestination::CreateSession { .. })
                )
            {
                let keys = request.inputs.iter().filter_map(|path| {
                    fingerprints
                        .get(path)
                        .and_then(|v| v.as_ref().ok())
                        .cloned()
                });
                if let Some(error) = loose_create_choice(&conn, &request.robot_id, keys)? {
                    reasons.push(error.message);
                }
            }
            if !unavailable && request.run_directory.is_some() {
                if let Some(destination) = &request.destination {
                    let (session, label) = match destination {
                        ImportDestination::CreateSession { label } => {
                            (String::new(), Some(label.clone()))
                        }
                        ImportDestination::AttachSession { session_id } => {
                            (session_id.clone(), None)
                        }
                    };
                    let mut assignment = Assignment {
                        session,
                        label,
                        recording: String::new(),
                        run_directory: request
                            .run_directory
                            .as_ref()
                            .map(std::fs::canonicalize)
                            .transpose()?,
                    };
                    if let Err(error) = self.recover_run_assignment_cached(
                        conn,
                        &request.inputs,
                        &request.robot_id,
                        &mut assignment,
                        c,
                        Some(fingerprints),
                    ) {
                        if stops(&error) {
                            return Err(error);
                        }
                        reasons.push(error.message);
                    }
                }
            }
            let state = if request.excluded || unavailable {
                ReviewState::Excluded
            } else if reasons.is_empty() {
                ReviewState::Ready
            } else {
                ReviewState::Decision
            };
            groups.push(ImportGroupReview {
                request,
                state,
                files,
                reasons,
            });
        }
        // Only valid, otherwise publishable groups may claim pending ownership.
        let mut pending: HashMap<(String, i64), Vec<String>> = HashMap::new();
        for group in groups.iter().filter(|g| g.state == ReviewState::Ready) {
            for path in &group.request.inputs {
                if let Some(Ok(key)) = fingerprints.get(path) {
                    let owners = pending.entry(key.clone()).or_default();
                    if !owners.contains(&group.request.robot_id) {
                        owners.push(group.request.robot_id.clone());
                    }
                }
            }
        }
        for group in groups.iter_mut().filter(|g| g.state == ReviewState::Ready) {
            for file in &mut group.files {
                if let Some(Ok(key)) = fingerprints.get(&file.path) {
                    for owner in pending.get(key).into_iter().flatten() {
                        if owner != &group.request.robot_id && !file.owners.contains(owner) {
                            file.owners.push(owner.clone());
                        }
                    }
                }
                if !file.duplicate
                    && !file.owners.is_empty()
                    && group.request.allow_additional_robot_for.as_ref()
                        != Some(&group.request.robot_id)
                {
                    group.reasons.push(format!(
                        "{}: Also selected for another robot. Allow importing to both robots.",
                        file.path.display()
                    ));
                    group.state = ReviewState::Decision;
                }
            }
        }
        Ok(ImportBatchReview { groups })
    }

    /// Re-review the whole request before publication, then use the existing
    /// importers, whose locked checks remain the final authority on ownership.
    pub fn execute_reviewed_batch_with_progress(
        &self,
        request: &ImportBatchRequest,
        c: &Control,
        mut progress: impl FnMut(usize, ImportPhase) -> Result<()>,
    ) -> ImportBatchOutcome {
        let (request, mut error) = expand_request(request, c);
        if error.is_none() {
            let count = request
                .groups
                .iter()
                .map(|g| g.inputs.len().max(usize::from(g.run_directory.is_some())))
                .sum();
            for index in 0..count {
                if let Err(stopped) = progress(index, ImportPhase::Checking) {
                    error = Some(stopped);
                    break;
                }
            }
        }
        let attachment = self.lifecycle(c).and_then(|life| {
            if !self.root.join("catalog.sqlite").exists() {
                return Err(Error::new(
                    "missing_library",
                    "Create a robot before import",
                ));
            }
            self.connect(false, c).map(|conn| (life, conn))
        });
        let reviewed = match error {
            Some(error) => Err(error),
            None => attachment
                .as_ref()
                .map_err(Clone::clone)
                .and_then(|(_, conn)| {
                    self.review_expanded_batch(conn, &request, c, &mut PreviewInspection::default())
                }),
        };
        let review = match reviewed {
            Ok(review) => review,
            Err(error) => {
                let count = request
                    .groups
                    .iter()
                    .map(|g| g.inputs.len().max(usize::from(g.run_directory.is_some())))
                    .sum();
                for index in 0..count {
                    let _ = progress(index, ImportPhase::NotAttempted);
                }
                return ImportBatchOutcome {
                    complete: false,
                    files: request
                        .groups
                        .iter()
                        .enumerate()
                        .flat_map(|(group_index, g)| {
                            let mut error = error.clone();
                            add_group_details(&mut error, group_index, &g.robot_id);
                            let paths = if g.inputs.is_empty() {
                                g.run_directory.iter().cloned().collect()
                            } else {
                                g.inputs.clone()
                            };
                            paths
                                .into_iter()
                                .map(|path| {
                                    crate::diagnostics::import_not_attempted(&path, &error);
                                    ImportFileResult {
                                        path,
                                        outcome: ImportFileOutcome::NotAttempted {
                                            error: error.clone(),
                                        },
                                    }
                                })
                                .collect::<Vec<_>>()
                        })
                        .collect(),
                };
            }
        };
        let (_life, conn) = attachment.unwrap();
        let mut files = Vec::new();
        let mut stopped: Option<Error> = None;
        for (group_index, group) in review.groups.into_iter().enumerate() {
            let mut paths = group.request.inputs.clone();
            if paths.is_empty() {
                paths.extend(group.request.run_directory.clone());
            }
            let skip = stopped.clone().or_else(|| {
                (group.state != ReviewState::Ready).then(|| {
                    Error::new(
                        if group.state == ReviewState::Excluded {
                            "excluded"
                        } else {
                            "required_choice"
                        },
                        if group.reasons.is_empty() {
                            "Excluded by user".into()
                        } else {
                            group.reasons.join("; ")
                        },
                    )
                })
            });
            if let Some(mut error) = skip {
                add_group_details(&mut error, group_index, &group.request.robot_id);
                for index in files.len()..files.len() + paths.len() {
                    let _ = progress(index, ImportPhase::NotAttempted);
                }
                files.extend(paths.into_iter().map(|path| {
                    crate::diagnostics::import_not_attempted(&path, &error);
                    ImportFileResult {
                        path,
                        outcome: ImportFileOutcome::NotAttempted {
                            error: error.clone(),
                        },
                    }
                }));
                continue;
            }
            let offset = files.len();
            let options = ImportOptions {
                allow_additional_robot: group.request.allow_additional_robot_for.as_ref()
                    == Some(&group.request.robot_id),
            };
            let batch = if let Some(destination) = group.request.destination {
                self.import_selection_on(
                    &conn,
                    &paths,
                    &group.request.robot_id,
                    options,
                    &ImportSelection {
                        destination,
                        run_directory: group.request.run_directory,
                    },
                    c,
                    |index, phase| progress(offset + index, phase),
                )
            } else {
                Ok(self.import_batch_on(
                    Some(&conn),
                    &paths,
                    &group.request.robot_id,
                    options,
                    c,
                    |index, phase| progress(offset + index, phase),
                ))
            };
            let mut batch = batch.unwrap_or_else(|error| ImportBatchOutcome {
                complete: false,
                files: paths
                    .into_iter()
                    .map(|path| ImportFileResult {
                        path,
                        outcome: ImportFileOutcome::NotAttempted {
                            error: error.clone(),
                        },
                    })
                    .collect(),
            });
            for file in &mut batch.files {
                if let ImportFileOutcome::Failed { error }
                | ImportFileOutcome::NotAttempted { error } = &mut file.outcome
                {
                    add_group_details(error, group_index, &group.request.robot_id);
                }
            }
            for file in &batch.files {
                if let ImportFileOutcome::Failed { error }
                | ImportFileOutcome::NotAttempted { error } = &file.outcome
                {
                    if stops(error) {
                        stopped = Some(error.clone());
                    }
                }
            }
            for (index, file) in batch.files.iter().enumerate() {
                let phase = match file.outcome {
                    ImportFileOutcome::Completed { .. } => ImportPhase::Completed,
                    ImportFileOutcome::Failed { .. } => ImportPhase::Failed,
                    ImportFileOutcome::NotAttempted { .. } => ImportPhase::NotAttempted,
                };
                // A notification cannot undo a committed result.
                let _ = progress(offset + index, phase);
            }
            files.extend(batch.files);
        }
        ImportBatchOutcome {
            complete: !files.is_empty()
                && files
                    .iter()
                    .all(|f| matches!(f.outcome, ImportFileOutcome::Completed { .. })),
            files,
        }
    }
}

/// Unicode paths keep the simple manifest syntax. Native non-Unicode paths use
/// an explicit platform encoding; they never become lossy executable filenames.
mod native_paths {
    use super::*;
    use serde::{Deserializer, Serializer};
    #[derive(Serialize, Deserialize)]
    #[serde(untagged, deny_unknown_fields)]
    enum NativePath {
        Text(String),
        #[cfg(windows)]
        Windows {
            windows_wide: Vec<u16>,
        },
        #[cfg(unix)]
        Unix {
            unix_bytes: Vec<u8>,
        },
    }
    impl From<&PathBuf> for NativePath {
        fn from(path: &PathBuf) -> Self {
            if let Some(text) = path.to_str() {
                return Self::Text(text.to_owned());
            }
            #[cfg(windows)]
            {
                use std::os::windows::ffi::OsStrExt;
                Self::Windows {
                    windows_wide: path.as_os_str().encode_wide().collect(),
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                Self::Unix {
                    unix_bytes: path.as_os_str().as_bytes().to_vec(),
                }
            }
        }
    }
    impl From<NativePath> for PathBuf {
        fn from(path: NativePath) -> Self {
            match path {
                NativePath::Text(text) => text.into(),
                #[cfg(windows)]
                NativePath::Windows { windows_wide } => {
                    use std::os::windows::ffi::OsStringExt;
                    std::ffi::OsString::from_wide(&windows_wide).into()
                }
                #[cfg(unix)]
                NativePath::Unix { unix_bytes } => {
                    use std::os::unix::ffi::OsStringExt;
                    std::ffi::OsString::from_vec(unix_bytes).into()
                }
            }
        }
    }
    pub fn serialize<S: Serializer>(
        paths: &[PathBuf],
        s: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        paths
            .iter()
            .map(NativePath::from)
            .collect::<Vec<_>>()
            .serialize(s)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> std::result::Result<Vec<PathBuf>, D::Error> {
        Ok(Vec::<NativePath>::deserialize(d)?
            .into_iter()
            .map(PathBuf::from)
            .collect())
    }
    pub mod optional {
        use super::*;
        pub fn serialize<S: Serializer>(
            path: &Option<PathBuf>,
            s: S,
        ) -> std::result::Result<S::Ok, S::Error> {
            path.as_ref().map(NativePath::from).serialize(s)
        }
        pub fn deserialize<'de, D: Deserializer<'de>>(
            d: D,
        ) -> std::result::Result<Option<PathBuf>, D::Error> {
            Ok(Option::<NativePath>::deserialize(d)?.map(PathBuf::from))
        }
    }
}

/// Add batch routing evidence without discarding importer diagnostics.
pub(crate) fn add_group_details(error: &mut Error, group_index: usize, robot: &str) {
    let details = error.details.get_or_insert_with(|| serde_json::json!({}));
    if !details.is_object() {
        *details = serde_json::json!({"original_details": details.clone()});
    }
    details["group_index"] = group_index.into();
    details["requested_robot"] = robot.into();
}
