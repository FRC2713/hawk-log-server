use super::*;
use duckdb::{Connection, OptionalExt, params};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SignalInput {
    pub name: String,
    pub aliases: Vec<String>,
    pub field_ids: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Signal {
    pub id: String,
    pub robot_id: String,
    pub name: String,
    pub revision: i64,
    pub aliases: Vec<String>,
    pub field_ids: Vec<String>,
}
pub(crate) fn read_signals(conn: &Connection, robot: Option<&str>) -> Result<Vec<Signal>> {
    let filter = robot
        .map(|r| format!(" WHERE robot_id={}", literal(r)))
        .unwrap_or_default();
    let mut signals = conn
        .prepare(&format!(
            "SELECT id,robot_id,name,revision FROM catalog.signals{filter} ORDER BY id"
        ))?
        .query_map([], |r| {
            Ok(Signal {
                id: r.get(0)?,
                robot_id: r.get(1)?,
                name: r.get(2)?,
                revision: r.get(3)?,
                aliases: vec![],
                field_ids: vec![],
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for signal in &mut signals {
        signal.aliases = conn
            .prepare("SELECT name FROM catalog.signal_aliases WHERE signal_id=? ORDER BY name")?
            .query_map([&signal.id], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        signal.field_ids = conn
            .prepare(
                "SELECT field_id FROM catalog.signal_fields WHERE signal_id=? ORDER BY field_id",
            )?
            .query_map([&signal.id], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
    }
    Ok(signals)
}
fn validate_input(
    conn: &Connection,
    robot: &str,
    input: &SignalInput,
    exclude: Option<&str>,
    signals: &[Signal],
) -> Result<()> {
    let exists: i64 = conn.query_row(
        "SELECT count(*) FROM catalog.robots WHERE id=?",
        [robot],
        |r| r.get(0),
    )?;
    if exists != 1 {
        return Err(Error::new("missing_entity", "Robot does not exist"));
    }
    if input.field_ids.is_empty() {
        return Err(Error::new(
            "invalid_arguments",
            "Choose at least one source field",
        ));
    }
    let mut names = HashSet::new();
    for signal in signals.iter().filter(|signal| signal.robot_id == robot) {
        if Some(signal.id.as_str()) == exclude {
            continue;
        }
        for name in std::iter::once(&signal.name).chain(signal.aliases.iter()) {
            for suffix in [
                "",
                "_origin_field_id",
                "_origin_source_id",
                "_origin_session_time_us",
                "_origin_sequence",
                "_origin_time_us",
            ] {
                names.insert(format!("{name}{suffix}").to_ascii_lowercase());
            }
        }
    }
    for name in std::iter::once(&input.name).chain(input.aliases.iter()) {
        let lower = name.to_ascii_lowercase();
        if name.trim() != name
            || name.is_empty()
            || name.chars().count() > 256
            || name.chars().any(char::is_control)
            || lower.starts_with("_hs_")
            || lower.starts_with("f_")
            || lower.starts_with("carried_")
        {
            return Err(Error::new(
                "invalid_name",
                "Use a name of 1–256 characters without surrounding spaces, control characters or reserved prefixes (_hs_, f_, carried_)",
            ));
        }
        for suffix in [
            "",
            "_origin_field_id",
            "_origin_source_id",
            "_origin_session_time_us",
            "_origin_sequence",
            "_origin_time_us",
        ] {
            if !names.insert(format!("{name}{suffix}").to_ascii_lowercase()) {
                return Err(Error::new(
                    "ambiguous_name",
                    "A name or its origin column is already used. Choose a different name",
                ));
            }
        }
    }
    let mut fields = HashSet::new();
    let mut declared = None;
    for field in &input.field_ids {
        if !fields.insert(field) {
            return Err(Error::new(
                "invalid_arguments",
                "Choose each source field only once",
            ));
        }
        let rows = conn
            .prepare("SELECT robot_id,declared_type,metadata FROM catalog.fields WHERE id=?")?
            .query_map([field], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if rows.len() != 1 {
            return Err(Error::new("missing_entity", "Source field does not exist"));
        }
        let (owner, kind, _) = &rows[0];
        if owner != robot {
            return Err(Error::new(
                "ownership_mismatch",
                "Choose source fields from this robot",
            ));
        }
        let associations = conn
            .prepare("SELECT signal_id FROM catalog.signal_fields WHERE field_id=?")?
            .query_map([field], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if associations.iter().any(|id| Some(id.as_str()) != exclude) {
            return Err(Error::new(
                "field_already_mapped",
                "This source field already belongs to another shared signal. Edit that signal first",
            ));
        }
        let sql_type = super::import::sql_type(kind);
        if declared.is_some_and(|d| d != sql_type) {
            return Err(Error::new(
                "incompatible_fields",
                "Declared types differ. Keep these fields separate",
            ));
        }
        declared = Some(sql_type);
    }
    Ok(())
}
/// Validate durable direct relationships, including semantic and SQL namespace rules.
pub(crate) fn validate_mappings(conn: &Connection) -> Result<()> {
    let invalid:i64=conn.query_row("SELECT
      (SELECT count(*) FROM (SELECT id FROM catalog.signals GROUP BY id HAVING count(*)<>1)) +
      (SELECT count(*) FROM catalog.signal_fields f WHERE NOT EXISTS(SELECT 1 FROM catalog.signals s WHERE s.id=f.signal_id)) +
      (SELECT count(*) FROM catalog.signal_aliases a WHERE NOT EXISTS(SELECT 1 FROM catalog.signals s WHERE s.id=a.signal_id)) +
      (SELECT count(*) FROM (SELECT field_id FROM catalog.signal_fields GROUP BY field_id HAVING count(*)<>1))",[],|r|r.get(0))?;
    if invalid != 0 {
        return Err(Error::new(
            "invalid_catalog",
            "Invalid shared signal relationships",
        ));
    }
    let signals = read_signals(conn, None)?;
    for signal in &signals {
        if signal.id.len() != 32
            || !signal.id.bytes().all(|b| b.is_ascii_hexdigit())
            || signal.revision < 1
        {
            return Err(Error::new(
                "invalid_catalog",
                "Invalid shared signal identity or revision",
            ));
        }
        validate_input(
            conn,
            &signal.robot_id,
            &SignalInput {
                name: signal.name.clone(),
                aliases: signal.aliases.clone(),
                field_ids: signal.field_ids.clone(),
            },
            Some(&signal.id),
            &signals,
        )
        .map_err(|e| Error::new("invalid_catalog", e.message))?;
    }
    Ok(())
}
impl Library {
    pub fn signals(&self, robot: &str, c: &Control) -> Result<Vec<Signal>> {
        self.snapshot(c)?.signals(Some(robot), c)
    }

    pub fn create_signal(&self, robot: &str, input: &SignalInput, c: &Control) -> Result<Signal> {
        self.save_signal_as(robot, &id(), None, input, &sync::Origin::local(), c)
    }
    pub fn update_signal(
        &self,
        robot: &str,
        signal: &str,
        expected_revision: i64,
        input: &SignalInput,
        c: &Control,
    ) -> Result<Signal> {
        self.save_signal_as(
            robot,
            signal,
            Some(expected_revision),
            input,
            &sync::Origin::local(),
            c,
        )
    }
    /// Create the signal with this ID when `expected_revision` is None, else update it.
    pub(crate) fn save_signal_as(
        &self,
        robot: &str,
        signal_id: &str,
        expected_revision: Option<i64>,
        input: &SignalInput,
        origin: &sync::Origin,
        c: &Control,
    ) -> Result<Signal> {
        let existing = expected_revision.map(|revision| (signal_id, revision));
        let submitted = input;
        let _life = self.lifecycle(c)?;
        let _writer = self.writer(c)?;
        let conn = self.connect(false, c)?;
        let _interrupt = InterruptGuard::start(&conn, c)?;
        conn.execute_batch("BEGIN")?;
        if let Some((signal, revision)) = existing {
            check_revision(&conn, robot, signal, revision)?;
        } else {
            let taken: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM catalog.signals WHERE id=?)",
                [signal_id],
                |r| r.get(0),
            )?;
            if taken {
                return Err(Error::new(
                    "conflict",
                    "A shared signal with this ID already exists",
                ));
            }
        }
        let mut canonical = input.clone();
        canonical.field_ids.clear();
        let mut requested = HashSet::new();
        for field in &input.field_ids {
            if !requested.insert(field) {
                return Err(Error::new(
                    "invalid_arguments",
                    "Choose each source field only once",
                ));
            }
            // Distinct declarations of one typed column map to that column once.
            let column: String = conn
                .query_row(
                    "SELECT substr(column_name,3) FROM catalog.fields WHERE id=?",
                    [field],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| Error::new("missing_entity", "Source field does not exist"))?;
            if !canonical.field_ids.contains(&column) {
                canonical.field_ids.push(column);
            }
        }
        let input = &canonical;
        let signals = read_signals(&conn, Some(robot))?;
        validate_input(&conn, robot, input, existing.map(|v| v.0), &signals)?;
        let reserved = super::names::column_reservations(&conn, robot, existing.map(|v| v.0))?;
        let retained: HashSet<String> = signals
            .iter()
            .filter(|signal| existing.is_some_and(|(id, _)| id == signal.id))
            .flat_map(|signal| std::iter::once(&signal.name).chain(&signal.aliases))
            .map(|name| name.to_ascii_lowercase())
            .collect();
        for name in std::iter::once(&input.name).chain(&input.aliases) {
            // Existing canonical aliases predate public metadata; preserve them.
            if retained.contains(&name.to_ascii_lowercase()) {
                continue;
            }
            if super::names::SUFFIXES
                .iter()
                .any(|suffix| reserved.contains(&format!("{name}{suffix}").to_ascii_lowercase()))
            {
                return Err(Error::new(
                    "ambiguous_name",
                    "A name or its origin column is reserved; choose a different name",
                ));
            }
        }
        let signal = signal_id.to_owned();
        let revision = existing.map(|v| v.1 + 1).unwrap_or(1);
        if existing.is_some() {
            delete_rows(&conn, &signal)?;
        }
        conn.execute(
            "INSERT INTO catalog.signals VALUES (?,?,?,?)",
            params![signal, robot, input.name, revision],
        )?;
        for field in &input.field_ids {
            conn.execute(
                "INSERT INTO catalog.signal_fields VALUES (?,?)",
                params![signal, field],
            )?;
        }
        for name in &input.aliases {
            conn.execute(
                "INSERT INTO catalog.signal_aliases VALUES (?,?)",
                params![signal, name],
            )?;
        }
        super::names::reserve_signals(&conn)?;
        conn.execute_batch("UPDATE catalog.library SET modified_sequence=modified_sequence+1")?;
        super::publication::publish(&conn, robot, c)?;
        sync::record(
            &conn,
            origin,
            &sync::Operation::SaveSignal {
                robot_id: robot.into(),
                signal_id: signal.clone(),
                expected_revision,
                input: submitted.clone(),
            },
        )?;
        c.check()?;
        let expected = Signal {
            id: signal,
            robot_id: robot.into(),
            name: input.name.clone(),
            revision,
            aliases: input.aliases.clone(),
            field_ids: input.field_ids.clone(),
        };
        let commit = conn.execute_batch("COMMIT");
        drop(_interrupt);
        drop(conn);
        if let Err(error) = commit {
            self.reconcile_signal(robot, &expected.id, Some(&expected), &error.into())?;
        }
        Ok(expected)
    }
    pub fn remove_signal(
        &self,
        robot: &str,
        signal: &str,
        expected_revision: i64,
        confirmation: Option<&str>,
        c: &Control,
    ) -> Result<()> {
        if confirmation != Some(signal) {
            return Err(Error::new(
                "confirmation_required",
                "Confirm removal with this shared signal's ID. Source fields and logs are preserved",
            ));
        }
        self.remove_signal_as(robot, signal, expected_revision, &sync::Origin::local(), c)
    }
    pub(crate) fn remove_signal_as(
        &self,
        robot: &str,
        signal: &str,
        expected_revision: i64,
        origin: &sync::Origin,
        c: &Control,
    ) -> Result<()> {
        let _life = self.lifecycle(c)?;
        let _writer = self.writer(c)?;
        let conn = self.connect(false, c)?;
        let _interrupt = InterruptGuard::start(&conn, c)?;
        conn.execute_batch("BEGIN")?;
        check_revision(&conn, robot, signal, expected_revision)?;
        delete_rows(&conn, signal)?;
        conn.execute_batch("UPDATE catalog.library SET modified_sequence=modified_sequence+1")?;
        super::publication::publish(&conn, robot, c)?;
        sync::record(
            &conn,
            origin,
            &sync::Operation::RemoveSignal {
                robot_id: robot.into(),
                signal_id: signal.into(),
                expected_revision,
            },
        )?;
        c.check()?;
        let commit = conn.execute_batch("COMMIT");
        drop(_interrupt);
        drop(conn);
        if let Err(error) = commit {
            self.reconcile_signal(robot, signal, None, &error.into())?;
        }
        Ok(())
    }

    // The caller retains the writer lock while this fresh, uncancelled snapshot
    // determines whether the complete intended mapping publication committed.
    fn reconcile_signal(
        &self,
        robot: &str,
        signal: &str,
        expected: Option<&Signal>,
        cause: &Error,
    ) -> Result<()> {
        let control = Control::default();
        let recovered = self.connect(true, &control).and_then(|conn| {
            let _interrupt = InterruptGuard::start(&conn, &control)?;
            conn.execute_batch("BEGIN")?;
            super::publication::validate_robot(&conn, robot, &control)?;
            let actual = read_signals(&conn, None)?
                .into_iter()
                .find(|value| value.id == signal);
            Ok(match (actual, expected) {
                (None, None) => true,
                (Some(actual), Some(expected)) => {
                    let mut aliases = expected.aliases.clone();
                    let mut fields = expected.field_ids.clone();
                    aliases.sort();
                    fields.sort();
                    actual.id == expected.id
                        && actual.robot_id == expected.robot_id
                        && actual.name == expected.name
                        && actual.revision == expected.revision
                        && actual.aliases == aliases
                        && actual.field_ids == fields
                }
                _ => false,
            })
        });
        match recovered {
            Ok(true) => Ok(()),
            Ok(false) => Err(Error::new("publication_failed", cause)),
            Err(_) => Err(Error::new(
                "indeterminate",
                format!("Cannot reconcile shared signal {signal}: {cause}"),
            )),
        }
    }
}
fn check_revision(conn: &Connection, robot: &str, signal: &str, expected: i64) -> Result<()> {
    let rows = conn
        .prepare("SELECT robot_id,revision FROM catalog.signals WHERE id=?")?
        .query_map([signal], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let Some((owner, revision)) = rows.first() else {
        return Err(Error::new(
            "missing_entity",
            "Shared signal no longer exists. Refresh the catalog",
        ));
    };
    if owner != robot {
        return Err(Error::new(
            "ownership_mismatch",
            "Shared signal belongs to another robot",
        ));
    }
    if *revision != expected {
        return Err(Error::new(
            "stale_revision",
            "Shared signal changed. Refresh the catalog and review your retained edits before saving again",
        ));
    }
    Ok(())
}
fn delete_rows(conn: &Connection, signal: &str) -> Result<()> {
    for table in ["signal_fields", "signal_aliases", "signals"] {
        conn.execute(
            &format!(
                "DELETE FROM catalog.{table} WHERE {}=?",
                if table == "signals" {
                    "id"
                } else {
                    "signal_id"
                }
            ),
            [signal],
        )?;
    }
    Ok(())
}

/// Exact SQL names and provenance names for every canonical name and alias.
pub(crate) fn names_selection() -> &'static str {
    "SELECT s.id AS signal_id,s.robot_id,s.revision,(SELECT f.declared_type FROM catalog.signal_fields sf JOIN catalog.fields f ON f.id=sf.field_id WHERE sf.signal_id=s.id LIMIT 1) AS declared_type,s.name AS canonical_name,n.name AS column_name,'lake.signals.\"' || replace(rb.preferred,'\"','\"\"') || '\"' AS relation,n.name || '_origin_time_us' AS origin_time_column FROM catalog.signals s JOIN catalog.name_bindings rb ON rb.kind='robot' AND rb.entity_id=s.robot_id JOIN (SELECT id AS signal_id,name FROM catalog.signals UNION ALL SELECT signal_id,name FROM catalog.signal_aliases) n ON n.signal_id=s.id"
}

#[cfg(test)]
use crate::core as interpretation_core;
#[cfg(test)]
#[path = "../../tests/common/interpretation_fixture.rs"]
mod reconciliation_fixture;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uncertain_mapping_commit_reconciles_content_removal_and_publication() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path().join("library")).unwrap();
        let c = Control::default();
        let robot = library.create_robot("Robot", 2026, None, &c).unwrap();
        let path = dir.path().join("mapping.wpilog");
        reconciliation_fixture::integers(&path, &[(1, 10, 7), (2, 20, 9)]);
        let source = reconciliation_fixture::import(
            &library,
            &path,
            &robot,
            super::super::import::ImportDestination::CreateSession {
                label: "One".into(),
            },
        );
        let x = reconciliation_fixture::field(&library, &source, "x")[2..].to_owned();
        let y = reconciliation_fixture::field(&library, &source, "y")[2..].to_owned();
        let input = SignalInput {
            name: "speed".into(),
            aliases: vec!["z_speed".into(), "a_speed".into()],
            field_ids: vec![y, x.clone()],
        };
        let signal = library.create_signal(&robot, &input, &c).unwrap();
        let cause = Error::new("database", "lost commit acknowledgement");
        library
            .reconcile_signal(&robot, &signal.id, Some(&signal), &cause)
            .unwrap();
        let mut missing = signal.clone();
        missing.id = id();
        assert_eq!(
            library
                .reconcile_signal(&robot, &missing.id, Some(&missing), &cause)
                .unwrap_err()
                .code,
            "publication_failed"
        );
        let mut next = signal.clone();
        next.revision += 1;
        assert_eq!(
            library
                .reconcile_signal(&robot, &signal.id, Some(&next), &cause)
                .unwrap_err()
                .code,
            "publication_failed"
        );
        for member in 0..3 {
            let mut wrong = signal.clone();
            match member {
                0 => wrong.name = "wrong".into(),
                1 => wrong.aliases.clear(),
                _ => wrong.field_ids = vec![x.clone()],
            }
            assert_eq!(
                library
                    .reconcile_signal(&robot, &signal.id, Some(&wrong), &cause)
                    .unwrap_err()
                    .code,
                "publication_failed"
            );
        }
        let updated = library
            .update_signal(
                &robot,
                &signal.id,
                signal.revision,
                &SignalInput {
                    name: "velocity".into(),
                    aliases: vec![],
                    field_ids: vec![x],
                },
                &c,
            )
            .unwrap();
        library
            .reconcile_signal(&robot, &signal.id, Some(&updated), &cause)
            .unwrap();
        assert_eq!(
            library
                .reconcile_signal(&robot, &signal.id, Some(&signal), &cause)
                .unwrap_err()
                .code,
            "publication_failed"
        );
        assert_eq!(
            library
                .reconcile_signal(&robot, &signal.id, None, &cause)
                .unwrap_err()
                .code,
            "publication_failed"
        );
        let conn = library.connect(false, &c).unwrap();
        conn.execute_batch("UPDATE catalog.raw_publications SET generator_version=999")
            .unwrap();
        assert_eq!(
            library
                .reconcile_signal(&robot, &signal.id, Some(&updated), &cause)
                .unwrap_err()
                .code,
            "indeterminate"
        );
        conn.execute_batch(&format!(
            "UPDATE catalog.raw_publications SET generator_version={}",
            publication::GENERATOR_VERSION
        ))
        .unwrap();
        library
            .remove_signal(&robot, &signal.id, updated.revision, Some(&signal.id), &c)
            .unwrap();
        library
            .reconcile_signal(&robot, &signal.id, None, &cause)
            .unwrap();
        conn.execute_batch("UPDATE catalog.raw_publications SET generator_version=999")
            .unwrap();
        assert_eq!(
            library
                .reconcile_signal(&robot, &signal.id, None, &cause)
                .unwrap_err()
                .code,
            "indeterminate"
        );
    }

    #[test]
    fn corrupt_relationships_and_explicit_evidence_are_rejected() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE SCHEMA catalog; CREATE TABLE catalog.robots(id VARCHAR); CREATE TABLE catalog.fields(id VARCHAR,robot_id VARCHAR,declared_type VARCHAR,metadata VARCHAR); CREATE TABLE catalog.signals(id VARCHAR,robot_id VARCHAR,name VARCHAR,revision BIGINT); CREATE TABLE catalog.signal_fields(signal_id VARCHAR,field_id VARCHAR); CREATE TABLE catalog.signal_aliases(signal_id VARCHAR,name VARCHAR); INSERT INTO catalog.robots VALUES ('robot'); INSERT INTO catalog.fields VALUES ('field','robot','int64',''); INSERT INTO catalog.signals VALUES ('aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','robot','speed',1); INSERT INTO catalog.signal_fields VALUES ('aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','field');").unwrap();
        validate_mappings(&conn).unwrap();
        for (bad, repair) in [
            (
                "INSERT INTO catalog.signal_aliases VALUES ('missing','alias')",
                "DELETE FROM catalog.signal_aliases",
            ),
            (
                "INSERT INTO catalog.signal_fields VALUES ('aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','field')",
                "DELETE FROM catalog.signal_fields; INSERT INTO catalog.signal_fields VALUES ('aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','field')",
            ),
            (
                "UPDATE catalog.fields SET robot_id='foreign'",
                "UPDATE catalog.fields SET robot_id='robot'",
            ),
            (
                "INSERT INTO catalog.signal_aliases VALUES ('aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','speed_origin_field_id')",
                "DELETE FROM catalog.signal_aliases",
            ),
            (
                "UPDATE catalog.signals SET revision=0",
                "UPDATE catalog.signals SET revision=1",
            ),
        ] {
            conn.execute_batch(bad).unwrap();
            assert!(validate_mappings(&conn).is_err(), "{bad}");
            conn.execute_batch(repair).unwrap();
            validate_mappings(&conn).unwrap();
        }
    }
}
