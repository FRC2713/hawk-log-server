use super::{Entry, Error, OptionalExt, Result, Store, catalog};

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
}
