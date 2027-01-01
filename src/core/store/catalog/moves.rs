//! Plan against the same catalog revision for review and commit. Only a split
//! changes which clocks can be used as references for the remaining recordings.
use super::{Metadata, conflict, ensure_session, invalid, session_metadata};
use crate::core::store::{
    Connection, Result, Store, alignment, device_names, event, file_id, match_link, session,
};
use duckdb::params;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveLogs {
    revision: i64,
    hashes: Vec<String>,
    robot: String,
    team: Option<i32>,
    season: Option<i32>,
    apply: bool,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Group {
    from: String,
    session_id: String,
    session: String,
    hashes: Vec<String>,
    split: bool,
}

#[derive(Default)]
struct Selection {
    name: String,
    hashes: Vec<String>,
    remaining: Option<String>,
}

impl Store {
    pub fn move_logs(&mut self, request: MoveLogs) -> Result<Vec<Group>> {
        let tx = self.conn.transaction()?;
        let revision: i64 = tx.query_row("SELECT revision FROM server_state", [], |r| r.get(0))?;
        if request.revision != revision {
            return Err(conflict(
                "The library changed. Refresh it and review your selection again.",
            ));
        }
        let mut selected: HashSet<_> = request.hashes.iter().map(String::as_str).collect();
        if selected.is_empty() || selected.len() != request.hashes.len() {
            return Err(invalid("Select one or more logs without duplicates."));
        }
        let mut target = Metadata {
            robot: request.robot,
            team: request.team,
            season: request.season,
            ..Metadata::default()
        };
        target.validate_robot()?;
        let destination = target.ids().0;
        let mut used = HashSet::new();
        let mut sessions = BTreeMap::<String, Selection>::new();
        // Read membership once, without repeating notes and knowledge per file.
        {
            let mut stmt = tx.prepare(
                "SELECT session_id, robot_id, session, sha256
                 FROM sessions JOIN alignments USING(session_id) JOIN source_files USING(source_id)
                 ORDER BY session_id, sha256",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let hash: String = row.get(3)?;
                let moving = selected.remove(hash.as_str());
                if row.get::<_, String>(1)? == destination {
                    used.insert(row.get::<_, String>(2)?);
                    continue;
                }
                let group = sessions.entry(row.get(0)?).or_default();
                if moving {
                    if group.hashes.is_empty() {
                        group.name = row.get(2)?;
                    }
                    group.hashes.push(hash);
                } else {
                    group.remaining = Some(hash);
                }
            }
        }
        if !selected.is_empty() {
            return Err(conflict(
                "A selected log was not found. Refresh the library and try again.",
            ));
        }
        // Preserve an incoming "Practice (2)" before allocating suffixes to
        // sessions named "Practice" that collide with the destination.
        let (unique, mut conflicts): (Vec<_>, Vec<_>) = sessions
            .into_iter()
            .filter(|(_, s)| !s.hashes.is_empty())
            .partition(|(_, s)| used.insert(s.name.clone()));
        for (_, s) in &mut conflicts {
            s.name = session::available_name(std::mem::take(&mut s.name), &used);
            used.insert(s.name.clone());
        }
        let mut plan = Vec::with_capacity(unique.len() + conflicts.len());
        for (from, selection) in unique.into_iter().chain(conflicts) {
            target.session = selection.name;
            let group = Group {
                from,
                session_id: target.ids().1,
                session: target.session.clone(),
                hashes: selection.hashes,
                split: selection.remaining.is_some(),
            };
            if request.apply {
                group.apply(&tx, &target, selection.remaining.as_deref())?;
            }
            plan.push(group);
        }
        if request.apply && !plan.is_empty() {
            tx.execute_batch("UPDATE server_state SET revision=revision+1")?;
            tx.commit()?;
        }
        Ok(plan)
    }
}

impl Group {
    fn apply(&self, tx: &Connection, target: &Metadata, remaining: Option<&str>) -> Result<()> {
        let first = file_id(&self.hashes[0]);
        // Shared overrides and annotations stay with the original group on a split.
        if let Some(remaining) = remaining {
            ensure_session(tx, target)?;
            let mut update = tx.prepare("UPDATE alignments SET session_id=? WHERE source_id=?")?;
            for hash in &self.hashes {
                update.execute(params![self.session_id, file_id(hash)])?;
            }
            alignment::recompute(tx, &file_id(remaining))?;
            alignment::recompute(tx, &first)?;
            event::refresh(tx, Some(&first))?;
            match_link::recompute_source(tx, &file_id(remaining))?;
            device_names::refresh(tx, &self.from)?;
            device_names::refresh(tx, &self.session_id)?;
        } else {
            let old = session_metadata(tx, &self.from)?
                .ok_or_else(|| conflict("Session not found. Refresh the library and try again."))?;
            let refresh = old.season != target.season;
            ensure_session(
                tx,
                &Metadata {
                    robot: target.robot.clone(),
                    team: target.team,
                    season: target.season,
                    session: self.session.clone(),
                    ..old
                },
            )?;
            tx.execute(
                "UPDATE alignments SET session_id=? WHERE session_id=?",
                params![self.session_id, self.from],
            )?;
            tx.execute("DELETE FROM knowledge WHERE session_id=?", [&self.from])?;
            tx.execute("DELETE FROM sessions WHERE session_id=?", [&self.from])?;
            if refresh {
                event::refresh(tx, Some(&first))?;
            }
        }
        match_link::recompute_source(tx, &first)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::store::{Decision, Upload};

    fn import(db: &mut Store, robot: &str, session: &str, filename: &str, data: &[u8]) -> String {
        db.upload(
            Upload {
                robot: robot.into(),
                session: session.into(),
                filename: filename.into(),
                team: Some(2713),
                season: Some(2026),
            },
            data,
        )
        .unwrap()
        .sha256
    }

    fn request(revision: i64, hashes: &[&str], apply: bool) -> MoveLogs {
        MoveLogs {
            revision,
            hashes: hashes.iter().map(|h| h.to_string()).collect(),
            robot: "Tempest".into(),
            team: Some(2713),
            season: Some(2026),
            apply,
        }
    }

    const HOOT: &[u8] = include_bytes!("../../../../tests/fixtures/synthetic-two-double.hoot");

    #[test]
    fn preview_and_move_preserve_whole_sessions_and_skip_destination_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Store::open(dir.path()).unwrap();
        let path = dir.path().join("paired.wpilog");
        crate::fixture::fixture(&path, false);
        let data = std::fs::read(&path).unwrap();
        let a = import(&mut db, "Meimcounting", "Practice", "paired.wpilog", &data);
        let b = import(&mut db, "Meimcounting", "Practice", "bus.hoot", HOOT);
        crate::fixture::fixture(&path, true);
        let c = import(
            &mut db,
            "Tempest",
            "Practice",
            "other.wpilog",
            &std::fs::read(path).unwrap(),
        );
        let mut entry = db
            .entries()
            .unwrap()
            .into_iter()
            .find(|e| e.sha256 == a)
            .unwrap();
        let expected = entry.metadata.clone();
        entry.metadata.notes = "Check brakes".into();
        entry.metadata.knowledge = "New gearbox".into();
        entry.metadata.match_number = Some(4);
        let original = db.edit(entry, &expected).unwrap();
        let reader = db.reader().unwrap();
        let before = reader.catalog(None).unwrap();
        let revision = before.revision;
        let hashes = [a.as_str(), b.as_str(), c.as_str()];
        let preview = db.move_logs(request(revision, &hashes, false)).unwrap();
        assert_eq!(preview.len(), 1);
        assert!(!preview[0].split);
        assert_eq!(preview[0].session, "Practice (2)");
        assert_eq!(db.entries().unwrap(), before.entries);
        assert_eq!(
            preview,
            db.move_logs(request(revision, &hashes, true)).unwrap()
        );
        let after = reader.catalog(None).unwrap();
        assert_eq!(after.revision, revision + 1);
        for hash in [&a, &b] {
            let info = &after.recordings[hash];
            assert_eq!(info.session_id, preview[0].session_id);
            assert_eq!(info.robot_id, after.recordings[&c].robot_id);
            assert_eq!(info.source_id, before.recordings[hash].source_id);
            assert_eq!(info.observations, before.recordings[hash].observations);
            let meta = &after
                .entries
                .iter()
                .find(|e| &e.sha256 == hash)
                .unwrap()
                .metadata;
            assert_eq!(meta.notes, "Check brakes");
            assert_eq!(meta.knowledge, "New gearbox");
            assert_eq!(meta.match_number, Some(4));
        }
        assert_eq!(
            before.recordings[&c].session_id,
            after.recordings[&c].session_id
        );
        assert!(
            session_metadata(&db.conn, &preview[0].from)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            db.decide(&original).unwrap(),
            Decision::Conflict(_)
        ));
        assert_eq!(import(&mut db, "Tempest", "", "renamed.wpilog", &data), a);
        let backup = dir.path().join("backup");
        let copy = dir.path().join("copy");
        db.backup(&backup).unwrap();
        Store::restore(&backup, &copy).unwrap();
        assert_eq!(
            Store::open(&copy).unwrap().entries().unwrap(),
            after.entries
        );
    }

    #[test]
    fn split_restores_recorded_details_and_realigns_both_sides() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Store::open(dir.path()).unwrap();
        let path = dir.path().join("match.wpilog");
        let mut hashes = Vec::new();
        for shift in [0u64, 100] {
            crate::fixture::metadata_fixture(
                &path,
                &[
                    ("/DriverStation/EventName", "string", b"TXFOR".to_vec()),
                    ("/SystemStats/SystemTimeValid", "boolean", vec![1]),
                    (
                        "/SystemStats/EpochTimeMicros",
                        "int64",
                        (1_774_000_000_000_000 + shift).to_le_bytes().to_vec(),
                    ),
                    (
                        "/SystemStats/EpochTimeMicros",
                        "int64",
                        (1_774_000_000_000_000 + shift).to_le_bytes().to_vec(),
                    ),
                ],
            );
            hashes.push(import(
                &mut db,
                "Meimcounting",
                "Race",
                "match.wpilog",
                &std::fs::read(&path).unwrap(),
            ));
        }
        let mut entry = db.entries().unwrap().remove(0);
        let expected = entry.metadata.clone();
        entry.metadata.knowledge = "Original group".into();
        entry.metadata.event_code = Some("2026other".into());
        db.edit(entry, &expected).unwrap();
        let reader = db.reader().unwrap();
        let before = reader.catalog(None).unwrap();
        let mut whole = request(before.revision, &[&hashes[0], &hashes[1]], true);
        whole.robot = "Practice".into();
        db.move_logs(whole).unwrap();
        let paired = reader.catalog(None).unwrap();
        for hash in &hashes {
            assert!(before.recordings[hash].offset_us.is_some());
            assert_eq!(
                before.recordings[hash].offset_us,
                paired.recordings[hash].offset_us
            );
            assert_eq!(
                before.recordings[hash].reference_source_id,
                paired.recordings[hash].reference_source_id
            );
        }
        let mut change = request(paired.revision, &[&hashes[0]], true);
        change.season = Some(2025);
        let plan = db.move_logs(change).unwrap();
        assert!(plan[0].split);
        let after = reader.catalog(None).unwrap();
        for hash in &hashes {
            let info = &after.recordings[hash];
            assert_eq!(info.reference_source_id, None);
            assert_eq!(info.offset_us, None);
            assert_eq!(info.alignment_warning.as_deref(), Some("Single recording"));
            let moved = hash == &hashes[0];
            assert_eq!(
                info.event_code.as_deref(),
                Some(if moved { "2025txfor" } else { "2026other" })
            );
            let meta = &after
                .entries
                .iter()
                .find(|e| &e.sha256 == hash)
                .unwrap()
                .metadata;
            assert_eq!(meta.knowledge, if moved { "" } else { "Original group" });
            assert_eq!(meta.robot, if moved { "Tempest" } else { "Practice" });
        }
    }

    #[test]
    fn stale_invalid_and_failed_moves_leave_the_catalog_intact() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Store::open(dir.path()).unwrap();
        let a = import(&mut db, "Meimcounting", "A", "a.hoot", HOOT);
        let b = import(
            &mut db,
            "Meimcounting",
            "B",
            "b.hoot",
            include_bytes!("../../../../tests/fixtures/text-states.hoot"),
        );
        let reader = db.reader().unwrap();
        let before = reader.catalog(None).unwrap();
        let rev = before.revision;
        assert_eq!(
            db.move_logs(request(rev - 1, &[&a], true))
                .unwrap_err()
                .code,
            "assignment_conflict"
        );
        for hashes in [vec![], vec![a.as_str(), &a], vec![&a, "missing"]] {
            assert!(db.move_logs(request(rev, &hashes, true)).is_err());
        }
        let mut invalid = request(rev, &[&a], true);
        invalid.team = Some(0);
        assert_eq!(db.move_logs(invalid).unwrap_err().code, "invalid_metadata");
        // Force the second knowledge insert to fail after the first group moved.
        let groups = db.move_logs(request(rev, &[&a, &b], false)).unwrap();
        assert_eq!(groups.len(), 2);
        db.conn
            .execute(
                "INSERT INTO knowledge VALUES (?, 'reserved')",
                [&groups[1].session_id],
            )
            .unwrap();
        assert!(db.move_logs(request(rev, &[&a, &b], true)).is_err());
        let after = reader.catalog(None).unwrap();
        assert_eq!(after.entries, before.entries);
        assert_eq!(after.revision, rev);
        assert!(
            session_metadata(&db.conn, &groups[0].session_id)
                .unwrap()
                .is_none()
        );
    }
}
