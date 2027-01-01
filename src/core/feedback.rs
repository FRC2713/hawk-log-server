//! Reports about the server from MCP agents. They live in feedback.sqlite so an
//! import never blocks a report and the CLI can read them while the server runs.
use super::*;
use rusqlite::{Connection, params};
use serde::Deserialize;

const MAX_TITLE: usize = 120;
const MAX_TOOL: usize = 100;
const MAX_BODY: usize = 64 * 1024;
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS reports (
  id TEXT PRIMARY KEY,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  kind TEXT NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL, tool TEXT,
  version TEXT NOT NULL, revision TEXT NOT NULL);";

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Bug,
    Suggestion,
    Feedback,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Bug => "bug",
            Self::Suggestion => "suggestion",
            Self::Feedback => "feedback",
        }
    }
}

/// What an agent sends.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Feedback {
    pub kind: Kind,
    pub title: String,
    pub body: String,
    pub tool: Option<String>,
}

/// A saved report with the time and server build that received it.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub id: String,
    pub created_at: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub tool: Option<String>,
    pub version: String,
    pub revision: String,
}

#[derive(Clone)]
pub struct FeedbackStore {
    file: PathBuf,
}

impl FeedbackStore {
    pub fn new(root: &Path) -> Self {
        Self {
            file: root.join("feedback.sqlite"),
        }
    }

    fn open(&self) -> Result<Connection> {
        let conn = Connection::open(&self.file)?;
        conn.busy_timeout(Duration::from_secs(10))?;
        conn.execute_batch(SCHEMA)?;
        Ok(conn)
    }

    /// Save a report and return its ID. The ID comes from the content, so a
    /// retry keeps the first copy.
    pub fn submit(&self, feedback: &Feedback) -> Result<String> {
        let title = feedback.title.trim();
        let body = feedback.body.trim();
        let tool = feedback.tool.as_deref().map(str::trim);
        let line = |text: &str, max: usize| {
            !text.is_empty() && text.chars().count() <= max && !text.chars().any(char::is_control)
        };
        if !line(title, MAX_TITLE) {
            return Err(Error::new(
                "invalid_arguments",
                format!("Use a one-line title of 1 to {MAX_TITLE} characters."),
            ));
        }
        if body.is_empty() || body.len() > MAX_BODY {
            return Err(Error::new(
                "invalid_arguments",
                "Use a body of up to 64 KiB. Keep only the relevant SQL and error text.",
            ));
        }
        if tool.is_some_and(|tool| !line(tool, MAX_TOOL)) {
            return Err(Error::new(
                "invalid_arguments",
                "Use the name of one Hawk tool, or leave tool out.",
            ));
        }
        let kind = feedback.kind.name();
        let id = derived_id(&[kind, title, body, tool.unwrap_or_default()]);
        self.open()?.execute(
            "INSERT INTO reports (id,kind,title,body,tool,version,revision) VALUES (?,?,?,?,?,?,?)
             ON CONFLICT(id) DO NOTHING",
            params![
                id,
                kind,
                title,
                body,
                tool,
                env!("CARGO_PKG_VERSION"),
                REVISION
            ],
        )?;
        Ok(id)
    }

    /// Every report, oldest first. Reading never creates the file.
    pub fn reports(&self) -> Result<Vec<Report>> {
        if !self.file.try_exists()? {
            return Ok(Vec::new());
        }
        let conn = self.open()?;
        let mut statement = conn.prepare(
            "SELECT id,created_at,kind,title,body,tool,version,revision
             FROM reports ORDER BY created_at,rowid",
        )?;
        Ok(statement
            .query_map([], |r| {
                Ok(Report {
                    id: r.get(0)?,
                    created_at: r.get(1)?,
                    kind: r.get(2)?,
                    title: r.get(3)?,
                    body: r.get(4)?,
                    tool: r.get(5)?,
                    version: r.get(6)?,
                    revision: r.get(7)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?)
    }

    /// Put back reports from a backup, keeping their original time and build.
    pub(super) fn restore(&self, reports: &[Report]) -> Result<()> {
        if reports.is_empty() {
            return Ok(());
        }
        let mut conn = self.open()?;
        let tx = conn.transaction()?;
        for r in reports {
            tx.execute(
                "INSERT INTO reports (id,created_at,kind,title,body,tool,version,revision)
                 VALUES (?,?,?,?,?,?,?,?)",
                params![
                    r.id,
                    r.created_at,
                    r.kind,
                    r.title,
                    r.body,
                    r.tool,
                    r.version,
                    r.revision
                ],
            )?;
        }
        Ok(tx.commit()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::store::Store;

    fn bug(title: &str, body: &str, tool: Option<&str>) -> Feedback {
        Feedback {
            kind: Kind::Bug,
            title: title.into(),
            body: body.into(),
            tool: tool.map(Into::into),
        }
    }

    #[test]
    fn reports_are_checked_and_saved_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = FeedbackStore::new(dir.path());
        assert!(store.reports()?.is_empty());
        assert!(!store.file.exists());

        let long = "x".repeat(MAX_BODY + 1);
        for bad in [
            bug(" ", "Body", None),
            bug("Two\nlines", "Body", None),
            bug(&"é".repeat(MAX_TITLE + 1), "Body", None),
            bug("Title", "\n", None),
            bug("Title", &long, None),
            bug("Title", "Body", Some("")),
        ] {
            assert_eq!(store.submit(&bad).unwrap_err().code, "invalid_arguments");
        }
        assert!(store.reports()?.is_empty());

        let first = bug(&"é".repeat(MAX_TITLE), &long[1..], Some("query"));
        let id = store.submit(&first)?;
        assert_eq!(store.submit(&first)?, id);
        assert_ne!(store.submit(&bug("Title", "Body", None))?, id);
        let reports = store.reports()?;
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].id, id);
        assert_eq!(reports[0].body.len(), MAX_BODY);
        assert_eq!(reports[0].tool.as_deref(), Some("query"));
        assert_eq!(reports[1].tool, None);
        assert_eq!(reports[1].version, env!("CARGO_PKG_VERSION"));
        assert!(reports[1].created_at.ends_with('Z'));
        Ok(())
    }

    #[test]
    fn reports_survive_backup_and_restore() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Store::open(&dir.path().join("library"))?;
        db.feedback().submit(&bug("Title", "Body", Some("query")))?;
        db.feedback().submit(&bug("Other", "Body", None))?;
        let (backup, copy) = (dir.path().join("backup"), dir.path().join("copy"));
        db.backup(&backup)?;
        Store::restore(&backup, &copy)?;
        assert_eq!(
            FeedbackStore::new(&copy).reports()?,
            db.feedback().reports()?
        );
        Ok(())
    }
}
