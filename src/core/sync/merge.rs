//! Resolve identities before replaying a standalone library into a populated server.
//! Only the operation queue changes here. The first pull installs the resulting
//! server catalog and its published telemetry together.
use super::*;

#[derive(Serialize, Deserialize)]
pub(crate) struct MergeCatalog {
    pub(super) library_id: String,
    robots: BTreeMap<String, Robot>,
    sessions: BTreeMap<String, Session>,
    assignments: Vec<Assignment>,
    signals: Vec<mappings::Signal>,
}

impl MergeCatalog {
    fn validate(&self) -> Result<()> {
        if self
            .assignments
            .iter()
            .any(|a| !self.sessions.contains_key(&a.session))
            || self
                .sessions
                .values()
                .any(|s| !self.robots.contains_key(&s.robot))
        {
            return Err(Error::new(
                "invalid_catalog",
                "A file assignment is missing its robot or session. Check the library before linking",
            ));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Robot {
    name: String,
    season: i32,
    team: Option<i32>,
}

fn normalized(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl Robot {
    fn key(&self) -> (Option<i32>, i32, String) {
        (self.team, self.season, normalized(&self.name))
    }
}

#[derive(Serialize, Deserialize)]
struct Session {
    robot: String,
    name: String,
    event: String,
    number: i64,
    match_type: i64,
    tags: Option<String>,
}

impl Session {
    fn match_key(&self) -> Option<(String, i64, i64)> {
        (self.number > 0 && !self.event.is_empty())
            .then(|| (normalized(&self.event), self.match_type, self.number))
    }
}

#[derive(Serialize, Deserialize)]
struct Assignment {
    digest: String,
    source: String,
    session: String,
    filename: String,
}

#[cfg(feature = "server")]
impl Library {
    pub(crate) fn merge_catalog(&self, c: &Control) -> Result<MergeCatalog> {
        let conn = self.connect(true, c)?;
        let _interrupt = InterruptGuard::start(&conn, c)?;
        conn.execute_batch("BEGIN")?;
        let catalog = read_catalog(&conn)?;
        conn.execute_batch("COMMIT")?;
        Ok(catalog)
    }
}

fn read_catalog(conn: &Connection) -> Result<MergeCatalog> {
    let library_id = conn.query_row("SELECT id FROM catalog.library", [], |r| r.get(0))?;
    let robots = conn
        .prepare("SELECT id,name,season,team FROM catalog.robots")?
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                Robot {
                    name: r.get(1)?,
                    season: r.get(2)?,
                    team: r.get(3)?,
                },
            ))
        })?
        .collect::<duckdb::Result<_>>()?;
    let sessions = conn
        .prepare(
            "SELECT s.id,s.robot_id,s.name,s.event,s.match_number,s.match_type,p.tags
         FROM catalog.sessions s LEFT JOIN catalog.practice_metadata p ON p.session_id=s.id",
        )?
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                Session {
                    robot: r.get(1)?,
                    name: r.get(2)?,
                    event: r.get(3)?,
                    number: r.get(4)?,
                    match_type: r.get(5)?,
                    tags: r.get(6)?,
                },
            ))
        })?
        .collect::<duckdb::Result<_>>()?;
    let assignments = conn
        .prepare(
            "SELECT f.sha256,s.id,r.session_id,s.original_path
         FROM catalog.files f JOIN catalog.sources s USING(sha256)
         JOIN catalog.recordings r ON r.id=s.recording_id",
        )?
        .query_map([], |r| {
            let path: String = r.get(3)?;
            Ok(Assignment {
                digest: r.get(0)?,
                source: r.get(1)?,
                session: r.get(2)?,
                filename: path.rsplit(['/', '\\']).next().unwrap_or_default().into(),
            })
        })?
        .collect::<duckdb::Result<_>>()?;
    // The canonical column ID depends on which log was imported first. Compare
    // the recorded channel and type instead, even for disjoint sets of files.
    let mut signals = mappings::read_signals(conn, None)?;
    if !signals.is_empty() {
        let channels = conn
            .prepare(
                "SELECT DISTINCT c.field_id,r.format,r.bus,r.device,r.path,c.sql_type
            FROM catalog.signal_fields f JOIN catalog.signal_columns c USING(field_id)
            JOIN catalog.recorded_signals r ON r.signal_id=c.signal_id",
            )?
            .query_map([], |r| {
                let parts: [String; 5] = [r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?];
                Ok((
                    r.get::<_, String>(0)?,
                    derived_id(&parts.each_ref().map(String::as_str)),
                ))
            })?
            .collect::<duckdb::Result<BTreeMap<_, _>>>()?;
        for signal in &mut signals {
            for field in &mut signal.field_ids {
                let channel = channels.get(field).ok_or_else(|| {
                    Error::new(
                        "invalid_catalog",
                        "Signal field is missing its recorded channel",
                    )
                })?;
                field.clone_from(channel);
            }
            signal.field_ids.sort_unstable();
        }
    }
    Ok(MergeCatalog {
        library_id,
        robots,
        sessions,
        assignments,
        signals,
    })
}

#[derive(Default)]
struct Plan {
    robots: BTreeMap<String, String>,
    sessions: BTreeMap<String, String>,
    duplicates: BTreeSet<String>,
    signals: BTreeSet<String>,
    practices: BTreeSet<String>,
}

fn conflict(message: String) -> Error {
    Error::new(
        "merge_conflict",
        format!("{message}. Review the two libraries before linking"),
    )
}

impl Plan {
    fn build(local: &MergeCatalog, shared: &MergeCatalog) -> Result<Self> {
        local.validate()?;
        shared.validate()?;
        let mut plan = Self::default();
        let mut robots = BTreeMap::<_, Vec<_>>::new();
        for (id, robot) in &shared.robots {
            robots.entry(robot.key()).or_default().push(id);
        }
        let mut matched = BTreeSet::new();
        for (id, robot) in &local.robots {
            let Some(matches) = robots.get(&robot.key()) else {
                if shared.robots.contains_key(id) {
                    return Err(conflict(format!("The details for {} differ", robot.name)));
                }
                continue;
            };
            if shared.robots.contains_key(id) && !matches.contains(&id) {
                return Err(conflict(format!("The details for {} differ", robot.name)));
            }
            let target = if matches.contains(&id) {
                id
            } else if matches.len() == 1 {
                matches[0]
            } else {
                return Err(conflict(format!(
                    "Several shared robots match {}",
                    robot.name
                )));
            };
            if !matched.insert(target) {
                return Err(conflict(format!(
                    "Several local robots match {}",
                    robot.name
                )));
            }
            plan.robots.insert(id.clone(), target.clone());
        }

        let mut files = BTreeMap::<_, Vec<_>>::new();
        for file in &shared.assignments {
            files.entry(&file.digest).or_default().push(file);
        }
        let mut paired = BTreeMap::new();
        for file in &local.assignments {
            let Some(known) = files.get(&file.digest) else {
                continue;
            };
            let session = &local.sessions[&file.session];
            let robot = &local.robots[&session.robot];
            let Some(other) = known.iter().find(|other| {
                plan.robots.get(&session.robot) == Some(&shared.sessions[&other.session].robot)
            }) else {
                let owner = &shared.robots[&shared.sessions[&known[0].session].robot];
                return Err(conflict(format!(
                    "{} belongs to {} here and {} in the shared library",
                    file.filename, robot.name, owner.name
                )));
            };
            let remote = &shared.sessions[&other.session];
            // Automatic practice labels follow filenames, which often change in transit.
            let automatic = session.tags.is_none() && session.name == file.filename;
            let remote_auto = remote.tags.is_none() && remote.name == other.filename;
            if session.match_key() != remote.match_key()
                || (session.match_key().is_none()
                    && !(automatic && remote_auto)
                    && normalized(&session.name) != normalized(&remote.name))
                || (session.tags.is_some() && remote.tags.is_some() && session.tags != remote.tags)
                || plan
                    .sessions
                    .insert(file.session.clone(), other.session.clone())
                    .is_some_and(|id| id != other.session)
                || paired
                    .insert(&other.session, &file.session)
                    .is_some_and(|id| id != &file.session)
            {
                return Err(conflict(format!(
                    "{} has different session assignments or tags ({} and {})",
                    file.filename, session.name, remote.name
                )));
            }
            if file.source != other.source {
                return Err(conflict(format!(
                    "{} has different additional robot assignments",
                    file.filename
                )));
            }
            if remote.tags.is_some() {
                plan.practices.insert(file.session.clone());
            }
            plan.duplicates.insert(file.source.clone());
        }

        // Distinct recordings of the same competition match can share a session.
        // Repeated practice names alone are insufficient to establish identity.
        let mut matches = BTreeMap::<_, Vec<_>>::new();
        for (id, session) in &shared.sessions {
            if let Some(key) = session.match_key() {
                matches.entry((&session.robot, key)).or_default().push(id);
            }
        }
        for (id, session) in &local.sessions {
            if !plan.sessions.contains_key(id)
                && let Some(robot) = plan.robots.get(&session.robot)
                && let Some(key) = session.match_key()
                && let Some(ids) = matches.get(&(robot, key))
                && let [target] = ids.as_slice()
            {
                plan.sessions.insert(id.clone(), (*target).clone());
            }
        }
        for signal in &local.signals {
            if let Some(other) = shared.signals.iter().find(|other| {
                plan.robots.get(&signal.robot_id) == Some(&other.robot_id)
                    && normalized(&signal.name) == normalized(&other.name)
            }) {
                if other.field_ids != signal.field_ids || other.aliases != signal.aliases {
                    return Err(conflict(format!(
                        "Signal {} has different fields or aliases",
                        signal.name
                    )));
                }
                plan.signals.insert(signal.id.clone());
            }
        }
        Ok(plan)
    }

    /// Return false for edits already represented by the shared catalog.
    fn translate(&self, op: &mut Operation, library: &str) -> Result<bool> {
        let robot = |id: &mut String| {
            if let Some(target) = self.robots.get(id) {
                id.clone_from(target)
            }
        };
        let session = |id: &mut String| {
            if let Some(target) = self.sessions.get(id) {
                id.clone_from(target)
            }
        };
        match op {
            Operation::CreateRobot { robot_id, .. } => {
                return Ok(!self.robots.contains_key(robot_id));
            }
            Operation::Import(import) => {
                if self.duplicates.contains(&import.source_id) {
                    return Ok(false);
                }
                robot(&mut import.robot_id);
                if self.sessions.contains_key(&import.session_id) {
                    session(&mut import.session_id);
                    import.session_label = None;
                }
            }
            Operation::UpdatePractice {
                robot_id,
                session_id,
                ..
            } => {
                if self.practices.contains(session_id) {
                    return Ok(false);
                }
                robot(robot_id);
                session(session_id);
            }
            Operation::SaveSignal {
                robot_id,
                signal_id,
                ..
            }
            | Operation::RemoveSignal {
                robot_id,
                signal_id,
                ..
            } => {
                if self.signals.contains(signal_id) {
                    return Ok(false);
                }
                robot(robot_id);
            }
            Operation::SetQueryName {
                name_kind,
                entity_id,
                ..
            } => match name_kind.as_str() {
                "robot" => robot(entity_id),
                "session" => session(entity_id),
                _ => {}
            },
            Operation::EstablishAlignment { session_id, .. } => session(session_id),
            Operation::ApplyAlignmentCandidate { candidate_json } => {
                let mut candidate: serde_json::Value = serde_json::from_str(candidate_json)
                    .map_err(|e| Error::new("invalid_catalog", e))?;
                candidate["library"] = library.into();
                for key in ["request", "target", "reference"] {
                    if let Some(id) = candidate[key]["session"]
                        .as_str()
                        .and_then(|id| self.sessions.get(id))
                    {
                        candidate[key]["session"] = id.clone().into();
                    }
                }
                *candidate_json = json(&candidate)?;
            }
            Operation::SaveKnowledge(request) => {
                let scope = |scope: &mut knowledge::Scope| {
                    if let knowledge::Scope::Robot { robot_id } = scope {
                        robot(robot_id)
                    }
                };
                scope(&mut request.note.scope);
                if let Some(confirmation) = &mut request.note.confirmation {
                    scope(&mut confirmation.scope)
                }
                for evidence in &mut request.note.evidence {
                    if let Some(data) = &mut evidence.telemetry {
                        data.robot_ids.iter_mut().for_each(robot);
                        data.session_ids.iter_mut().for_each(session);
                    }
                }
            }
        }
        Ok(true)
    }
}

pub(super) fn prepare_operations(
    conn: &Connection,
    library: &str,
    shared: Option<&MergeCatalog>,
    c: &Control,
) -> Result<()> {
    let plan = match shared {
        Some(shared) => Plan::build(&read_catalog(conn)?, shared)?,
        None => Plan::default(),
    };
    let edits = conn
        .prepare(
            "SELECT operation_id,request_json FROM catalog.operations
         WHERE status='pending' AND (? OR kind='apply_alignment_candidate')",
        )?
        .query_map([shared.is_some()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<duckdb::Result<Vec<_>>>()?;
    for (id, request) in edits {
        c.check()?;
        let mut op =
            serde_json::from_str(&request).map_err(|e| Error::new("invalid_catalog", e))?;
        if !plan.translate(&mut op, library)? {
            conn.execute(
                "UPDATE catalog.operations SET status='synced' WHERE operation_id=?",
                [id],
            )?;
        } else {
            let translated = json(&op)?;
            if translated != request {
                conn.execute(
                    "UPDATE catalog.operations SET request_json=? WHERE operation_id=?",
                    params![translated, id],
                )?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(id: &str, name: &str) -> MergeCatalog {
        let robot = Robot {
            name: "Hawk".into(),
            season: 2026,
            team: Some(2713),
        };
        let session = Session {
            robot: id.into(),
            name: name.into(),
            event: String::new(),
            number: 0,
            match_type: 0,
            tags: None,
        };
        let assignment = Assignment {
            digest: "digest".into(),
            source: "source".into(),
            session: id.into(),
            filename: "file.wpilog".into(),
        };
        MergeCatalog {
            library_id: id.into(),
            robots: BTreeMap::from([(id.into(), robot)]),
            sessions: BTreeMap::from([(id.into(), session)]),
            assignments: vec![assignment],
            signals: vec![],
        }
    }

    #[test]
    fn overlap_maps_the_session_before_replaying_its_other_files() {
        let local = catalog("local", "Practice");
        let shared = catalog("server", "Practice");
        let plan = Plan::build(&local, &shared).unwrap();
        let mut operation = Operation::Import(ImportOperation {
            robot_id: "local".into(),
            source_id: "new".into(),
            sha256: "different".into(),
            byte_length: 10,
            format: "wpilog".into(),
            session_id: "local".into(),
            recording_id: "recording".into(),
            session_label: Some("Practice".into()),
            original_path: "path".into(),
            run_directory: None,
            relative_path: "log".into(),
            allow_additional_robot: false,
        });
        assert!(plan.translate(&mut operation, "server").unwrap());
        let Operation::Import(import) = operation else {
            unreachable!()
        };
        assert_eq!(import.session_id, "server");
        assert_eq!(import.robot_id, "server");
        assert_eq!(import.session_label, None);
        assert!(plan.duplicates.contains("source"));
    }

    #[test]
    fn conflicting_sessions_and_signal_definitions_stop_the_link() {
        let mut local = catalog("local", "Morning");
        let mut shared = catalog("server", "Afternoon");
        assert_eq!(
            Plan::build(&local, &shared).err().unwrap().code,
            "merge_conflict"
        );
        shared.sessions.get_mut("server").unwrap().name = "Morning".into();
        let signal = |id: &str, field: &str| mappings::Signal {
            id: id.into(),
            robot_id: id.into(),
            name: "Speed".into(),
            revision: 1,
            field_ids: vec![field.into()],
            aliases: vec![],
        };
        local.signals.push(signal("local", "left"));
        shared.signals.push(signal("server", "right"));
        assert_eq!(
            Plan::build(&local, &shared).err().unwrap().code,
            "merge_conflict"
        );
        shared.signals[0].field_ids = vec!["left".into()];
        assert!(
            Plan::build(&local, &shared)
                .unwrap()
                .signals
                .contains("local")
        );
    }
}
