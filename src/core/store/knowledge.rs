use super::{Entry, Error, OptionalExt, Result, Store, catalog, params};

/// Notes go out with every robot list, so keep them short.
const MAX_ROBOT_NOTES: usize = 4 * 1024;

impl Store {
    /// Session knowledge is shared by all its sources. Use one recording to
    /// reuse the catalog's validation, stale edit check and revision update.
    pub fn save_knowledge(&mut self, session: &str, expected: &str, body: String) -> Result<()> {
        let (source, sha256, filename) = self
            .conn
            .query_row(
                "SELECT source_id, sha256, filename FROM sources WHERE session_id=? LIMIT 1",
                [session],
                |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| Error::new("not_found", "Session not found. Check the session ID."))?;
        let current = catalog::read(&self.conn, &source)?;
        if current.knowledge != expected {
            return Err(Error::new(
                "assignment_conflict",
                "Session knowledge changed. Read it again before saving.",
            ));
        }
        let mut metadata = current.clone();
        metadata.knowledge = body;
        self.edit(
            Entry {
                sha256,
                filename,
                metadata,
            },
            &current,
        )?;
        Ok(())
    }

    pub fn save_robot_notes(&mut self, robot: &str, expected: &str, body: &str) -> Result<()> {
        if body.len() > MAX_ROBOT_NOTES || body.contains('\0') {
            return Err(Error::new(
                "invalid_metadata",
                "Limit robot notes to 4 KiB and remove null characters.",
            ));
        }
        let tx = self.conn.transaction()?;
        let current: String = tx
            .query_row(
                "SELECT coalesce(body, '') FROM robots LEFT JOIN robot_notes USING (robot_id)
                 WHERE robot_id=?",
                [robot],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| Error::new("not_found", "Robot not found. Check the robot ID."))?;
        if current != expected {
            return Err(Error::new(
                "assignment_conflict",
                "Robot notes changed after you opened them. Reload them and add your edit again.",
            ));
        }
        tx.execute(
            "INSERT OR REPLACE INTO robot_notes VALUES (?, ?)",
            params![robot, body],
        )?;
        tx.execute_batch("UPDATE server_state SET revision=revision+1")?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::store::{Metadata, Upload};
    use serde_json::json;

    #[test]
    fn robot_notes_survive_uploads_and_backups() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Store::open(&dir.path().join("library"))?;
        db.upload(
            Upload {
                robot: "Hawk".into(),
                team: None,
                season: None,
                session: "Q1".into(),
                filename: "a.hoot".into(),
            },
            include_bytes!("../../../tests/fixtures/synthetic-two-double.hoot"),
        )?;
        let robot = Metadata {
            robot: "Hawk".into(),
            session: "Q1".into(),
            ..Metadata::default()
        }
        .ids()
        .0;
        let before = db.entries()?;
        db.save_robot_notes(&robot, "", "Module 0 is front left.")?;
        for (id, expected, body, code) in [
            (robot.as_str(), "", "Lost edit", "assignment_conflict"),
            ("none", "", "Text", "not_found"),
            (
                &robot,
                "Module 0 is front left.",
                &"x".repeat(4097),
                "invalid_metadata",
            ),
        ] {
            assert_eq!(
                db.save_robot_notes(id, expected, body).unwrap_err().code,
                code
            );
        }
        // Notes are not part of a log's details, so the log still counts as unchanged.
        assert_eq!(db.entries()?, before);

        let (backup, copy) = (dir.path().join("backup"), dir.path().join("copy"));
        db.backup(&backup)?;
        Store::restore(&backup, &copy)?;
        let found = Store::open(&copy)?
            .reader()?
            .query("SELECT body FROM robot_notes")?;
        assert_eq!(json!(found.rows), json!([["Module 0 is front left."]]));
        Ok(())
    }
}
