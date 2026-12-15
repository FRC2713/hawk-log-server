use super::*;
use duckdb::{Connection, params};
use locking::Lock;

/// Library metadata version. Libraries in another version are recreated and reimported.
pub(crate) const SCHEMA_VERSION: i64 = 18;

/// One immutable file, shared by every source assignment of the same content.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Original {
    pub sha256: String,
    pub byte_length: i64,
    pub path: String,
}

impl Original {
    pub(crate) fn checked_path(&self) -> Result<&str> {
        let id = import::file_id(&self.sha256);
        if self.sha256.len() != 64
            || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            || self.byte_length < 0
            || (self.path != format!("originals/{id}.wpilog")
                && self.path != format!("originals/{id}.hoot"))
        {
            return Err(Error::new(
                "invalid_catalog",
                "Invalid original file identity",
            ));
        }
        Ok(&self.path)
    }
}

/// The raw SQL star projection is a durable part of the catalog contract.
pub(crate) fn validate_raw_columns(conn: &Connection) -> Result<()> {
    let invalid: i64 = conn.query_row("SELECT
        (SELECT count(*) FROM catalog.fields f WHERE (SELECT count(*) FROM catalog.raw_columns o WHERE f.column_name='f_' || o.field_id AND o.robot_id=f.robot_id)<>1)
        + (SELECT count(*) FROM catalog.raw_columns o WHERE o.ordinal IS NULL OR o.ordinal<0 OR NOT EXISTS (SELECT 1 FROM catalog.fields f WHERE f.id=o.field_id AND f.column_name='f_' || o.field_id AND f.robot_id=o.robot_id))
        + (SELECT count(*) FROM (SELECT robot_id,ordinal FROM catalog.raw_columns GROUP BY robot_id,ordinal HAVING count(*)<>1))
        + (SELECT count(*) FROM (SELECT field_id FROM catalog.raw_columns GROUP BY field_id HAVING count(*)<>1))", [], |r| r.get(0))?;
    if invalid != 0 {
        return Err(Error::new(
            "invalid_catalog",
            "Missing or invalid raw column ordering bindings",
        ));
    }
    Ok(())
}

/// Validate only the robot whose bindings are about to be used or published.
pub(crate) fn validate_robot_raw_columns(conn: &Connection, robot: &str) -> Result<()> {
    let robot = literal(robot);
    let invalid:i64 = conn.query_row(&format!("SELECT
        (SELECT count(*) FROM catalog.fields f WHERE f.robot_id={robot} AND (SELECT count(*) FROM catalog.raw_columns o WHERE f.column_name='f_' || o.field_id AND o.robot_id=f.robot_id)<>1)
        + (SELECT count(*) FROM catalog.raw_columns o WHERE o.robot_id={robot} AND (o.ordinal IS NULL OR o.ordinal<0 OR NOT EXISTS (SELECT 1 FROM catalog.fields f WHERE f.id=o.field_id AND f.column_name='f_' || o.field_id AND f.robot_id=o.robot_id)))
        + (SELECT count(*) FROM (SELECT ordinal FROM catalog.raw_columns WHERE robot_id={robot} GROUP BY ordinal HAVING count(*)<>1))
        + (SELECT count(*) FROM (SELECT field_id FROM catalog.raw_columns WHERE robot_id={robot} GROUP BY field_id HAVING count(*)<>1))"),[],|r|r.get(0))?;
    if invalid != 0 {
        return Err(Error::new(
            "invalid_catalog",
            "Missing or invalid raw column ordering bindings",
        ));
    }
    Ok(())
}

/// Full registry audit for archive and recovery. Ordinary imports validate only the incoming keys.
pub(crate) fn validate_signal_registry(conn: &Connection) -> Result<()> {
    let invalid = || {
        Error::new(
            "invalid_catalog",
            "Invalid recorded signal or typed column binding",
        )
    };
    let mut signals = std::collections::HashMap::new();
    let mut rows = conn.prepare(
        "SELECT robot_id,signal_id,format,bus,device,path FROM catalog.recorded_signals",
    )?;
    for row in rows.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    })? {
        let (robot, id, format, bus, device, path) = row?;
        if id != super::import::signal_registry::identity(&robot, &format, &bus, &device, &path)
            || signals.insert(id, (robot, path)).is_some()
        {
            return Err(invalid());
        }
    }
    let broken:i64 = conn.query_row("SELECT
       (SELECT count(*) FROM (SELECT signal_id,sql_type FROM catalog.signal_columns GROUP BY ALL HAVING count(*)<>1))
       +(SELECT count(*) FROM (SELECT field_id FROM catalog.signal_columns GROUP BY ALL HAVING count(*)<>1))
       +(SELECT count(*) FROM catalog.recorded_signals s ANTI JOIN catalog.signal_columns c USING(signal_id))
       +(SELECT count(*) FROM catalog.signal_columns c ANTI JOIN catalog.recorded_signals s USING(signal_id))
       +(SELECT count(*) FROM catalog.signal_columns c ANTI JOIN catalog.raw_columns o USING(field_id))
       +(SELECT count(*) FROM catalog.raw_columns o ANTI JOIN catalog.signal_columns c USING(field_id))", [], |r|r.get(0))?;
    if broken != 0 {
        return Err(invalid());
    }
    let mut rows=conn.prepare("SELECT f.robot_id,f.name,f.declared_type,c.sql_type,c.signal_id,s.format,s.bus,s.device,f.metadata,p.format,p.bus FROM catalog.fields f JOIN catalog.signal_columns c ON f.column_name='f_' || c.field_id JOIN catalog.recorded_signals s USING(signal_id) LEFT JOIN catalog.source_provenance p ON p.source_id=f.source_id")?;
    let mut rows = rows.query([])?;
    while let Some(row) = rows.next()? {
        let (robot, path, declared, sql_type, signal): (String, String, String, String, String) = (
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
        );
        if signals.get(&signal) != Some(&(robot, path))
            || super::import::sql_type(&declared) != sql_type
        {
            return Err(invalid());
        }
        let format: String = row.get(5)?;
        let original_format: Option<String> = row.get(9)?;
        if original_format.as_deref() != Some(format.as_str()) {
            return Err(invalid());
        }
        if format == "hoot" {
            let metadata: String = row.get(8)?;
            let metadata: serde_json::Value =
                serde_json::from_str(&metadata).map_err(|_| invalid())?;
            let bus: String = row.get(6)?;
            let device: String = row.get(7)?;
            if metadata["bus"].as_str() != Some(bus.as_str())
                || metadata["device"].as_str().unwrap_or("") != device
            {
                return Err(invalid());
            }
        } else if format != "wpilog" {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(crate) fn payload_column(declared: &str) -> &'static str {
    match declared {
        "boolean" => "value_boolean",
        "int64" => "value_bigint",
        "float" => "value_float",
        "double" => "value_double",
        "string" | "json" => "value_varchar",
        "boolean[]" => "value_boolean_list",
        "int64[]" => "value_bigint_list",
        "float[]" => "value_float_list",
        "double[]" => "value_double_list",
        "string[]" => "value_varchar_list",
        _ => "value_blob",
    }
}

pub(crate) fn create_payload_table_sql(robot: &str) -> String {
    format!(
        "CREATE TABLE telemetry.robot_{robot} (source_id VARCHAR, field_id VARCHAR, source_sequence BIGINT, source_time_us BIGINT, value_boolean BOOLEAN, value_bigint BIGINT, value_float FLOAT, value_double DOUBLE, value_varchar VARCHAR, value_blob BLOB, value_boolean_list BOOLEAN[], value_bigint_list BIGINT[], value_float_list FLOAT[], value_double_list DOUBLE[], value_varchar_list VARCHAR[])"
    )
}
#[derive(Clone)]
pub struct Library {
    pub root: PathBuf,
}
impl Library {
    /// Development reset: callers must obtain explicit confirmation first.
    #[cfg(any(feature = "desktop", test))]
    pub(crate) fn reset_library(&self, c: &Control) -> Result<()> {
        let root = normalize_path(std::fs::canonicalize(&self.root)?);
        if root != self.root || root.parent().is_none() {
            return Err(Error::new(
                "invalid_path",
                "Library folder changed. Reopen the library before deleting it.",
            ));
        }
        let _life = self.exclusive_lifecycle(c)?;
        let _writer = self.writer(c)?;
        // Opening must not attach a partially deleted catalog after a restart.
        let marker = root.join("reset-in-progress");
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker)
        {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        // Keep lock files in place so other processes cannot lock replacement inodes.
        // Never enumerate and delete arbitrary user files or sibling archives.
        for name in [
            "data",
            "originals",
            "staging",
            "history-recovery",
            "catalog.sqlite-wal",
            "catalog.sqlite-shm",
            "catalog.sqlite",
        ] {
            let path = root.join(name);
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if normalize_path(std::fs::canonicalize(&path)?) != path {
                return Err(Error::new(
                    "invalid_path",
                    "Library contains a linked path. Remove the link before deleting the library.",
                ));
            }
            if metadata.is_dir() {
                std::fs::remove_dir_all(path)?;
            } else {
                std::fs::remove_file(path)?;
            }
        }
        std::fs::remove_file(marker)?;
        Ok(())
    }

    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        std::fs::create_dir_all(root.as_ref())?;
        Ok(Self {
            root: normalize_path(std::fs::canonicalize(root)?),
        })
    }
    pub(crate) fn lifecycle(&self, c: &Control) -> Result<Lock> {
        Lock::acquire(&self.root, "lifecycle.lock", false, c)
    }
    pub(crate) fn exclusive_lifecycle(&self, c: &Control) -> Result<Lock> {
        Lock::acquire(&self.root, "lifecycle.lock", true, c)
    }
    pub(crate) fn writer(&self, c: &Control) -> Result<Lock> {
        Lock::acquire(&self.root, "writer.lock", true, c)
    }
    pub(crate) fn connect(&self, readonly: bool, c: &Control) -> Result<Connection> {
        self.connect_inner(readonly, c, true)
    }
    pub(crate) fn connect_inner(
        &self,
        readonly: bool,
        c: &Control,
        validate: bool,
    ) -> Result<Connection> {
        self.connect_configured(readonly, c, validate, None)
    }

    pub(crate) fn connect_query(
        &self,
        c: &Control,
        spill: &Path,
        memory_limit: &str,
    ) -> Result<Connection> {
        self.connect_configured(true, c, true, Some((spill, memory_limit)))
    }

    fn connect_configured(
        &self,
        readonly: bool,
        c: &Control,
        validate: bool,
        query_spill: Option<(&Path, &str)>,
    ) -> Result<Connection> {
        c.check()?;
        if self.root.join("reset-in-progress").try_exists()? {
            return Err(Error::new(
                "reset_failed",
                "Library deletion did not finish. This folder is preserved because external readers may still need its files. Use a new library directory and import original logs; recovery requires a supported offline procedure with all external clients closed.",
            ));
        }
        let config = duckdb::Config::default().allow_unsigned_extensions()?;
        let conn = Connection::open_in_memory_with_flags(config)?;
        let watchdog = InterruptGuard::start(&conn, c)?;
        let result = (|| -> Result<()> {
            conn.execute_batch("SET autoinstall_known_extensions=false; SET autoload_known_extensions=false; SET threads=4; SET memory_limit='2GB'; SET preserve_insertion_order=true; SET checkpoint_on_detach=DISABLED; PRAGMA disable_checkpoint_on_shutdown;")?;
            if let Some((spill, memory_limit)) = query_spill {
                conn.execute_batch(&format!(
                    "SET temp_directory={}; SET max_temp_directory_size='10GiB'; SET memory_limit={};",
                    path_sql(spill), literal(memory_limit)
                ))?;
            }
            for name in ["sqlite_scanner", "ducklake"] {
                c.check()?;
                let p = runtime_dir()?.join(format!("{name}.duckdb_extension"));
                if !p.is_file() {
                    return Err(Error::new(
                        "runtime_missing",
                        format!(
                            "Missing packaged extension: {}. Run python scripts/package_runtime.py",
                            p.display()
                        ),
                    ));
                }
                conn.execute_batch(&format!("LOAD {}", path_sql(&p)))?;
            }
            let catalog = self.root.join("catalog.sqlite");
            if readonly && !catalog.exists() {
                return Err(Error::new(
                    "missing_library",
                    "Create a robot to initialize this library",
                ));
            }
            c.check()?;
            conn.execute_batch(&format!(
                "ATTACH {} AS lake (DATA_PATH {}, AUTOMATIC_MIGRATION false{}); USE lake;",
                literal(&format!(
                    "ducklake:sqlite:{}",
                    catalog.to_string_lossy().replace('\\', "/")
                )),
                path_sql(&self.root.join("data")),
                if readonly { ", READ_ONLY" } else { "" }
            ))?;
            c.check()?;
            let sqlite_version: String = conn.query_row(
                "SELECT * FROM sqlite_query('__ducklake_metadata_lake', 'SELECT sqlite_version()')",
                [],
                |r| r.get(0),
            )?;
            if sqlite_version != "3.54.1" {
                return Err(Error::new(
                    "runtime_incompatible",
                    format!(
                        "Packaged SQLite must be 3.54.1 with the WAL-reset fix; found {sqlite_version}. Rebuild the packaged runtime."
                    ),
                ));
            }
            c.check()?;
            let wal: String = conn.query_row(
                "SELECT * FROM sqlite_query('__ducklake_metadata_lake', 'PRAGMA journal_mode')",
                [],
                |r| r.get(0),
            )?;
            if wal != "wal" {
                return Err(Error::new(
                    "runtime_incompatible",
                    format!("Catalog requires SQLite WAL mode; found {wal}"),
                ));
            }
            if validate {
                // Relationship validation reads several metadata tables. Keep its
                // preflight consistent while another client publishes an edit.
                conn.execute_batch("BEGIN")?;
                self.validate_schema(&conn)?;
                conn.execute_batch("COMMIT")?;
            }
            Ok(())
        })();
        drop(watchdog);
        c.check().and(result)?;
        Ok(conn)
    }
    fn validate_format(&self, conn: &Connection) -> Result<()> {
        let versions = conn
            .prepare("SELECT schema_version FROM catalog.library")
            .and_then(|mut q| {
                q.query_map([], |r| r.get::<_, i64>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()
            });
        if !matches!(&versions,Ok(v) if v.as_slice()==[SCHEMA_VERSION]) {
            let mut error = Error::new(
                "unsupported_schema",
                "This library uses an unsupported metadata version. Create a new library and reimport the original logs.",
            );
            error.details = Some(
                serde_json::json!({"path":self.root,"metadata_version":format!("{versions:?}"),"supported":[SCHEMA_VERSION]}),
            );
            return Err(error);
        }
        let layout = conn
            .prepare("SELECT layout,version FROM catalog.storage_layout")
            .and_then(|mut q| {
                q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
                    .collect::<std::result::Result<Vec<_>, _>>()
            });
        if !matches!(&layout,Ok(v) if v.as_slice()==[("typed_payload".to_owned(),1)]) {
            let mut error = Error::new(
                "unsupported_layout",
                "This library uses an unsupported telemetry format. Create a new library and reimport the original logs.",
            );
            error.details = Some(
                serde_json::json!({"path":self.root,"layout":format!("{layout:?}"),"supported":"typed_payload1"}),
            );
            return Err(error);
        }
        Ok(())
    }
    fn validate_schema(&self, conn: &Connection) -> Result<()> {
        self.validate_format(conn)?;
        validate_session_references(conn)?;
        super::alignment::validate(conn)?;
        super::mappings::validate_mappings(conn)?;
        super::names::validate(conn)?;
        Ok(())
    }
    pub fn initialize(&self, c: &Control) -> Result<()> {
        let _life = self.lifecycle(c)?;
        let _writer = self.writer(c)?;
        let existing = self.root.join("catalog.sqlite").exists();
        if existing {
            self.connect(false, c)?;
            return Ok(());
        }
        self.initialize_catalog(c, existing, &id(), 0).map(|_| ())
    }

    pub(crate) fn initialize_catalog(
        &self,
        c: &Control,
        existing: bool,
        library_id: &str,
        modified_sequence: i64,
    ) -> Result<Connection> {
        std::fs::create_dir_all(self.root.join("originals"))?;
        std::fs::create_dir_all(self.root.join("staging"))?;
        let sqlite = rusqlite::Connection::open(self.root.join("catalog.sqlite"))
            .map_err(|e| Error::new("sqlite", e))?;
        sqlite
            .pragma_update(None, "journal_mode", "wal")
            .map_err(|e| Error::new("sqlite", e))?;
        let mode: String = sqlite
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .map_err(|e| Error::new("sqlite", e))?;
        if mode != "wal" {
            return Err(Error::new(
                "sqlite",
                "SQLite catalog did not enter WAL mode",
            ));
        }
        drop(sqlite);
        let conn = self.connect_inner(false, c, existing)?;
        conn.execute_batch("BEGIN; CREATE SCHEMA IF NOT EXISTS catalog; CREATE SCHEMA IF NOT EXISTS telemetry;
 CREATE TABLE IF NOT EXISTS catalog.library (id VARCHAR, schema_version INTEGER, modified_sequence BIGINT);
 CREATE TABLE IF NOT EXISTS catalog.storage_layout (layout VARCHAR, version INTEGER);
 CREATE TABLE IF NOT EXISTS catalog.robots (id VARCHAR, name VARCHAR, season INTEGER, team INTEGER, created_sequence BIGINT, revision BIGINT);
 CREATE TABLE IF NOT EXISTS catalog.sessions (id VARCHAR, robot_id VARCHAR, kind VARCHAR, event VARCHAR, match_number BIGINT, match_type BIGINT, name VARCHAR, modified_sequence BIGINT);
 CREATE TABLE IF NOT EXISTS catalog.practice_metadata (session_id VARCHAR, tags VARCHAR);
 CREATE TABLE IF NOT EXISTS catalog.session_references (session_id VARCHAR, source_id VARCHAR, method VARCHAR, version INTEGER);
 CREATE TABLE IF NOT EXISTS catalog.alignments (session_id VARCHAR, source_id VARCHAR, session_key VARCHAR, source_key VARCHAR, start_time_us BIGINT, end_time_us BIGINT, offset_us BIGINT, method VARCHAR, residual_us BIGINT, uncertainty_us BIGINT, anchor_count BIGINT, warning VARCHAR, evidence_json VARCHAR);
 CREATE TABLE IF NOT EXISTS catalog.recordings (id VARCHAR, session_id VARCHAR, clock VARCHAR, alignment VARCHAR);
 CREATE TABLE IF NOT EXISTS catalog.files (sha256 VARCHAR, byte_length BIGINT, retained_path VARCHAR);
 CREATE TABLE IF NOT EXISTS catalog.sources (id VARCHAR, robot_id VARCHAR, recording_id VARCHAR, sha256 VARCHAR, original_path VARCHAR, decoder VARCHAR, format_version INTEGER, revision BIGINT, modified_sequence BIGINT, publication_token VARCHAR, observations BIGINT);
 CREATE TABLE IF NOT EXISTS catalog.fields (id VARCHAR, robot_id VARCHAR, source_id VARCHAR, entry_id BIGINT, lifecycle BIGINT, name VARCHAR, declared_type VARCHAR, column_name VARCHAR, metadata VARCHAR);
 CREATE TABLE IF NOT EXISTS catalog.signals (id VARCHAR, robot_id VARCHAR, name VARCHAR, revision BIGINT);
 CREATE TABLE IF NOT EXISTS catalog.signal_fields (signal_id VARCHAR, field_id VARCHAR);
 CREATE TABLE IF NOT EXISTS catalog.signal_aliases (signal_id VARCHAR, name VARCHAR);
 CREATE TABLE IF NOT EXISTS catalog.recorded_signals (robot_id VARCHAR, signal_id VARCHAR, format VARCHAR, bus VARCHAR, device VARCHAR, path VARCHAR);
 CREATE TABLE IF NOT EXISTS catalog.signal_columns (signal_id VARCHAR, field_id VARCHAR, sql_type VARCHAR);
 CREATE TABLE IF NOT EXISTS catalog.raw_columns (field_id VARCHAR, robot_id VARCHAR, ordinal BIGINT);
 CREATE TABLE IF NOT EXISTS catalog.source_provenance (source_id VARCHAR, robot_id VARCHAR, recording_id VARCHAR, format VARCHAR, run_directory VARCHAR, relative_path VARCHAR, bus VARCHAR, header_json VARCHAR, diagnostics_json VARCHAR);
 CREATE TABLE IF NOT EXISTS catalog.knowledge (id VARCHAR, revision BIGINT, title VARCHAR, claim VARCHAR, scope_kind VARCHAR, robot_id VARCHAR, season INTEGER, status VARCHAR, record_json VARCHAR);
 CREATE TABLE IF NOT EXISTS catalog.knowledge_operations (operation_id VARCHAR, request_json VARCHAR, outcome_json VARCHAR);
 CREATE TABLE IF NOT EXISTS catalog.history (id VARCHAR, created_ms BIGINT, outcome VARCHAR, record_json VARCHAR, sql_text VARCHAR, name VARCHAR, robot_id VARCHAR, session_id VARCHAR, source_id VARCHAR, robot_label VARCHAR, session_label VARCHAR, source_label VARCHAR);
 CREATE TABLE IF NOT EXISTS catalog.history_operations (operation_id VARCHAR, request_json VARCHAR, outcome_json VARCHAR);
 CREATE TABLE IF NOT EXISTS catalog.controls (source_id VARCHAR, record_sequence BIGINT, source_time_us BIGINT, payload BLOB);
 COMMIT;")?;
        let n: i64 = conn.query_row("SELECT count(*) FROM catalog.library", [], |r| r.get(0))?;
        if n == 0 {
            conn.execute_batch(
                "BEGIN; INSERT INTO catalog.storage_layout VALUES ('typed_payload',1)",
            )?;
            conn.execute(
                "INSERT INTO catalog.library VALUES (?,?,?)",
                params![library_id, SCHEMA_VERSION, modified_sequence],
            )?;
            conn.execute_batch(super::names::SCHEMA)?;
            conn.execute_batch(super::sync::SCHEMA)?;
            super::publication::initialize(&conn)?;
            conn.execute_batch("COMMIT")?;
        }
        Ok(conn)
    }
    pub fn create_robot(
        &self,
        name: &str,
        season: i32,
        team: Option<i32>,
        c: &Control,
    ) -> Result<String> {
        self.create_robot_as(&id(), name, season, team, &sync::Origin::local(), c)
    }
    pub(crate) fn create_robot_as(
        &self,
        robot: &str,
        name: &str,
        season: i32,
        team: Option<i32>,
        origin: &sync::Origin,
        c: &Control,
    ) -> Result<String> {
        if name.trim().is_empty()
            || !(1900..=9999).contains(&season)
            || team.is_some_and(|x| x <= 0)
        {
            return Err(Error::new(
                "invalid_arguments",
                "Robot requires a name, season (1900â€“9999), and optional positive team",
            ));
        }
        if robot.is_empty() || !robot.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::new("invalid_arguments", "Robot IDs are hexadecimal"));
        }
        let _life = self.lifecycle(c)?;
        let _writer = self.writer(c)?;
        c.check()?;
        let existing = self.root.join("catalog.sqlite").exists();
        let conn = if existing {
            Some(self.connect(false, c)?)
        } else {
            None
        };
        let conn = match conn {
            Some(conn) => conn,
            None => self.initialize_catalog(c, false, &id(), 0)?,
        };
        conn.execute_batch(
            "BEGIN; UPDATE catalog.library SET modified_sequence=modified_sequence+1;",
        )?;
        let taken: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM catalog.robots WHERE id=?)",
            [robot],
            |r| r.get(0),
        )?;
        if taken {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(Error::new(
                "conflict",
                "A robot with this ID already exists",
            ));
        }
        conn.execute(
            "INSERT INTO catalog.robots SELECT ?,?,?,?,modified_sequence,1 FROM catalog.library",
            params![robot, name.trim(), season, team],
        )?;
        conn.execute_batch(&create_payload_table_sql(robot))?;
        super::names::publish_robot(&conn, robot, name.trim(), season, team)?;
        super::publication::publish(&conn, robot, c)?;
        sync::record(
            &conn,
            origin,
            &sync::Operation::CreateRobot {
                robot_id: robot.into(),
                name: name.trim().into(),
                season,
                team,
            },
        )?;
        c.check()?;
        conn.execute_batch("COMMIT")?;
        Ok(robot.into())
    }
    /// Change only analyst-owned practice metadata in one publication transaction.
    pub fn update_practice(
        &self,
        robot: &str,
        session: &str,
        name: &str,
        tags: &[String],
        c: &Control,
    ) -> Result<()> {
        self.update_practice_as(robot, session, name, tags, None, &sync::Origin::local(), c)
    }
    /// `previous` holds the values the editor saw; a replay refuses other current values.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_practice_as(
        &self,
        robot: &str,
        session: &str,
        name: &str,
        tags: &[String],
        previous: Option<(&String, &Vec<String>)>,
        origin: &sync::Origin,
        c: &Control,
    ) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 256 || name.chars().any(char::is_control) {
            return Err(Error::new(
                "invalid_arguments",
                "Practice name must contain 1â€“256 characters without control characters",
            ));
        }
        let tags = normalize_tags(tags)?;
        let conn = self.connect(false, c)?;
        let _life = self.lifecycle(c)?;
        let _writer = self.writer(c)?;
        let _interrupt = InterruptGuard::start(&conn, c)?;
        conn.execute_batch("BEGIN")?;
        let mut statement =
            conn.prepare("SELECT robot_id, kind FROM catalog.sessions WHERE id=?")?;
        let identities = statement
            .query_map([session], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(statement);
        let Some((owner, kind)) = identities.first() else {
            return Err(Error::new("missing_entity", "Session does not exist"));
        };
        if owner != robot {
            return Err(Error::new(
                "ownership_mismatch",
                "Session belongs to a different robot",
            ));
        }
        if kind != "practice" {
            return Err(Error::new(
                "protected_session",
                "Only practice metadata can be edited",
            ));
        }
        let (current_name, current_tags): (String, Option<String>) = conn.query_row(
            "SELECT s.name,p.tags FROM catalog.sessions s LEFT JOIN catalog.practice_metadata p ON p.session_id=s.id WHERE s.id=?",
            [session],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let current_tags: Vec<String> = current_tags
            .map(|tags| serde_json::from_str(&tags))
            .transpose()
            .map_err(|e| Error::new("invalid_catalog", e))?
            .unwrap_or_default();
        if let Some((previous_name, previous_tags)) = previous {
            let unchanged = &current_name == previous_name && &current_tags == previous_tags;
            let already = current_name == name && current_tags == tags;
            if !unchanged && !already {
                return Err(Error::new(
                    "conflict",
                    "Someone else changed this practice. Review their name and tags, then edit again",
                ));
            }
        }
        conn.execute_batch("UPDATE catalog.library SET modified_sequence=modified_sequence+1")?;
        conn.execute("UPDATE catalog.sessions SET name=?, modified_sequence=(SELECT modified_sequence FROM catalog.library) WHERE id=? AND robot_id=?", params![name, session, robot])?;
        conn.execute(
            "DELETE FROM catalog.practice_metadata WHERE session_id=?",
            [session],
        )?;
        conn.execute(
            "INSERT INTO catalog.practice_metadata VALUES (?,?)",
            params![
                session,
                serde_json::to_string(&tags).map_err(|e| Error::new("serialization", e))?
            ],
        )?;
        sync::record(
            &conn,
            origin,
            &sync::Operation::UpdatePractice {
                robot_id: robot.into(),
                session_id: session.into(),
                name: name.into(),
                tags,
                previous_name: current_name,
                previous_tags: current_tags,
            },
        )?;
        c.check()?;
        conn.execute_batch("COMMIT")?;
        Ok(())
    }

    pub fn search_sessions(
        &self,
        search: &str,
        robot: Option<&str>,
        c: &Control,
    ) -> Result<query::QueryResult> {
        let snapshot = self.snapshot(c)?;
        let limits = query::Limits {
            rows: 1_000_000,
            bytes: 64 * 1024 * 1024,
        };
        let robots =
            snapshot.execute("SELECT id,name,season,team FROM catalog.robots", limits, c)?;
        if !robots.complete {
            return Err(Error::new(
                "catalog_limit",
                "Robot discovery exceeded its limit",
            ));
        }
        if robot.is_some_and(|id| !robots.rows.iter().any(|row| row[0].as_str() == Some(id))) {
            return Err(Error::new("missing_entity", "Robot does not exist"));
        }
        let mut sessions = snapshot.execute(&sessions_selection(), limits, c)?;
        if !sessions.complete {
            return Err(Error::new(
                "catalog_limit",
                "Session search exceeded its limit",
            ));
        }
        let robots: std::collections::HashMap<_, _> = robots
            .rows
            .iter()
            .map(|row| (row[0].as_str().unwrap_or_default(), row))
            .collect();
        let mut matched = Vec::new();
        for row in sessions.rows {
            c.check()?;
            let owner = row[1].as_str().unwrap_or_default();
            let Some(robot_row) = robots.get(owner) else {
                continue;
            };
            let text = |v: &serde_json::Value| {
                v.as_str().map(str::to_owned).unwrap_or_else(|| {
                    if v.is_null() {
                        String::new()
                    } else {
                        v.to_string()
                    }
                })
            };
            let tags: Vec<String> = serde_json::from_str(row[8].as_str().unwrap_or("[]"))
                .map_err(|e| Error::new("catalog_metadata", e))?;
            if robot.is_none_or(|id| id == owner)
                && session_matches(
                    search,
                    &robot_row.iter().map(text).collect::<Vec<_>>(),
                    &text(&row[2]),
                    &text(&row[3]),
                    &text(&row[4]),
                    &text(&row[5]),
                    &text(&row[6]),
                    &tags,
                )
            {
                matched.push(row);
            }
        }
        sessions.rows = matched;
        c.check()?;
        Ok(sessions)
    }

    /// Logical file lengths, including catalog, data, staging and originals. Links
    /// and Windows reparse points are excluded; no target outside the root is read.
    pub fn managed_storage(&self, c: &Control) -> Result<ManagedStorage> {
        let _life = self.lifecycle(c)?;
        if self.root.join("catalog.sqlite").exists() {
            self.connect(true, c)?;
        }
        let mut pending = vec![(self.root.clone(), 0usize)];
        let mut bytes = 0u64;
        let mut entries = 0u64;
        let mut skipped_links = 0u64;
        while let Some((directory, depth)) = pending.pop() {
            c.check()?;
            if depth > 128 {
                return Err(Error::new(
                    "storage_limit",
                    "Managed storage traversal exceeded its depth limit",
                ));
            }
            if is_link(&std::fs::symlink_metadata(&directory)?) {
                skipped_links += 1;
                continue;
            }
            for entry in std::fs::read_dir(&directory)? {
                c.check()?;
                let entry = entry?;
                entries += 1;
                if entries > 1_000_000 || depth > 128 {
                    return Err(Error::new(
                        "storage_limit",
                        "Managed storage traversal exceeded its entry or depth limit",
                    ));
                }
                let metadata = std::fs::symlink_metadata(entry.path())?;
                if is_link(&metadata) {
                    skipped_links += 1;
                    continue;
                }
                if metadata.is_dir() {
                    pending.push((entry.path(), depth + 1));
                } else if metadata.is_file() {
                    bytes = bytes
                        .checked_add(metadata.len())
                        .ok_or_else(|| Error::new("storage_limit", "Managed size overflow"))?;
                }
            }
        }
        Ok(ManagedStorage {
            path: self.root.clone(),
            total_bytes: bytes,
            skipped_links,
        })
    }

    pub fn runtime_info(&self, c: &Control) -> Result<serde_json::Value> {
        let _life = self.lifecycle(c)?;
        let conn = self.connect(true, c)?;
        let sqlite: String = conn.query_row(
            "SELECT * FROM sqlite_query('__ducklake_metadata_lake', 'SELECT sqlite_source_id()')",
            [],
            |r| r.get(0),
        )?;
        let duckdb: String = conn.query_row("SELECT version()", [], |r| r.get(0))?;
        let mut statement=conn.prepare("SELECT extension_name, extension_version FROM duckdb_extensions() WHERE loaded ORDER BY extension_name")?;
        let extensions = statement
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(
            serde_json::json!({"duckdb":duckdb,"sqlite_version":"3.54.1","sqlite_source_id":sqlite,"journal_mode":"wal","decoder":super::import::DECODER,"decoders":[super::import::DECODER,super::import::HOOT_DECODER],"extensions":extensions,"package":serde_json::from_slice::<serde_json::Value>(&std::fs::read(runtime_dir()?.join("manifest.json"))?).map_err(|e|Error::new("runtime_manifest",e))?}),
        )
    }
    pub fn discover(
        &self,
        kind: &str,
        robot: Option<&str>,
        c: &Control,
    ) -> Result<query::QueryResult> {
        if ![
            "robots",
            "sessions",
            "recordings",
            "files",
            "sources",
            "fields",
            "signals",
            "signal_names",
            "alignments",
            "source_provenance",
        ]
        .contains(&kind)
        {
            return Err(Error::new(
                "invalid_arguments",
                "Expected robots, sessions, recordings, files, sources, fields, or source_provenance",
            ));
        }
        let snapshot = self.snapshot(c)?;
        if let Some(robot_id) = robot {
            let found = snapshot.execute(
                &format!(
                    "SELECT id FROM catalog.robots WHERE id={}",
                    literal(robot_id)
                ),
                query::Limits::default(),
                c,
            )?;
            if found.rows.is_empty() {
                return Err(Error::new(
                    "missing_entity",
                    "Robot does not exist; list catalog robots",
                ));
            }
        }
        if kind == "signal_names" {
            let filter = robot
                .map(|id| format!(" WHERE robot_id={}", literal(id)))
                .unwrap_or_default();
            return snapshot.execute(
                &format!(
                    "SELECT * FROM ({}) names{filter}",
                    super::mappings::names_selection()
                ),
                query::Limits::default(),
                c,
            );
        }
        if kind == "alignments" {
            let filter = robot
                .map(|r| format!(" WHERE s.robot_id={}", literal(r)))
                .unwrap_or_default();
            return snapshot.execute(&format!("SELECT a.*,s.robot_id,ref.source_id AS reference_source_id FROM catalog.alignments a JOIN catalog.sources s ON s.id=a.source_id LEFT JOIN catalog.session_references ref ON ref.session_id=a.session_id{filter}"),query::Limits::default(),c);
        }
        if kind == "files" {
            let filter = robot.map(|id|format!(" WHERE EXISTS (SELECT 1 FROM catalog.sources s WHERE s.sha256=f.sha256 AND s.robot_id={})",literal(id))).unwrap_or_default();
            return snapshot.execute(
                &format!("SELECT f.* FROM catalog.files f{filter} ORDER BY sha256"),
                query::Limits::default(),
                c,
            );
        }
        if kind == "sources" {
            let filter = robot
                .map(|id| format!(" WHERE s.robot_id={}", literal(id)))
                .unwrap_or_default();
            return snapshot.execute(&format!("SELECT s.id,s.robot_id,s.recording_id,s.sha256,f.byte_length,f.retained_path,s.* EXCLUDE(id,robot_id,recording_id,sha256), coalesce((SELECT a.method FROM catalog.alignments a WHERE a.source_id=s.id),'unknown') AS alignment,ref.method AS reference_method,ref.version AS reference_version FROM catalog.sources s JOIN catalog.files f USING(sha256) JOIN catalog.recordings r ON r.id=s.recording_id LEFT JOIN catalog.session_references ref ON ref.session_id=r.session_id AND ref.source_id=s.id{filter}"), query::Limits::default(),c);
        }
        let filter = if let Some(robot) = robot {
            if kind == "recordings" {
                return snapshot.execute(&format!("SELECT r.* FROM catalog.recordings r JOIN catalog.sessions s ON r.session_id=s.id WHERE s.robot_id={}", literal(robot)), query::Limits::default(), c);
            }
            format!(
                " WHERE {}={}",
                if kind == "robots" { "id" } else { "robot_id" },
                literal(robot)
            )
        } else {
            String::new()
        };
        let selection = if kind == "fields" {
            let selection = fields_selection();
            return snapshot.execute(&format!("{selection}{filter}"), query::Limits::default(), c);
        } else if kind == "sessions" {
            return snapshot.execute(
                &format!(
                    "{}{}",
                    sessions_selection(),
                    filter.replace("robot_id=", "s.robot_id=")
                ),
                query::Limits::default(),
                c,
            );
        } else {
            format!("SELECT * FROM catalog.{kind}")
        };
        snapshot.execute(
            &format!(
                "{selection}{filter}{}",
                if kind == "robots" {
                    " ORDER BY created_sequence DESC"
                } else {
                    ""
                }
            ),
            query::Limits::default(),
            c,
        )
    }
}

pub(crate) fn normalize_path(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(local) = text.strip_prefix(r"\\?\") {
        PathBuf::from(local)
    } else {
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reset_library_removes_managed_data_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path().join("library")).unwrap();
        let c = Control::default();
        library.initialize(&c).unwrap();
        for name in ["originals", "data", "staging", "history-recovery"] {
            std::fs::create_dir_all(library.root.join(name)).unwrap();
            std::fs::write(library.root.join(name).join("sample"), "data").unwrap();
        }
        std::fs::write(dir.path().join("external.wpilog"), "original").unwrap();
        std::fs::write(library.root.join("notes.txt"), "keep").unwrap();
        let conn = library.connect(false, &c).unwrap();
        conn.execute_batch("UPDATE catalog.library SET schema_version=2")
            .unwrap();
        drop(conn);
        library.reset_library(&c).unwrap();
        assert!(!library.root.join("catalog.sqlite").exists());
        for name in ["originals", "data", "staging", "history-recovery"] {
            assert!(!library.root.join(name).exists());
        }
        assert!(dir.path().join("external.wpilog").exists());
        assert!(library.root.join("notes.txt").exists());
        std::fs::write(library.root.join("reset-in-progress"), "").unwrap();
        assert_eq!(
            library.connect(true, &c).err().unwrap().code,
            "reset_failed"
        );
        library.reset_library(&c).unwrap(); // Retry after an interrupted reset is harmless.
        assert!(!library.root.join("reset-in-progress").exists());
        library.initialize(&c).unwrap();
        library.connect(true, &c).unwrap();
    }

    #[test]
    fn reset_library_waits_for_readers_before_deleting() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        std::fs::write(library.root.join("catalog.sqlite"), "untouched").unwrap();
        let reader = library.lifecycle(&Control::default()).unwrap();
        let control = Control::new(Duration::from_millis(50));
        assert!(library.reset_library(&control).is_err());
        assert_eq!(
            std::fs::read_to_string(library.root.join("catalog.sqlite")).unwrap(),
            "untouched"
        );
        drop(reader);
    }
    #[test]
    fn open_checks_metadata_and_layout_independently_without_scanning_bindings() {
        for (mutation, code) in [
            (
                "UPDATE catalog.library SET schema_version=1",
                "unsupported_schema",
            ),
            (
                "UPDATE catalog.library SET schema_version=2",
                "unsupported_schema",
            ),
            (
                "UPDATE catalog.library SET schema_version=3",
                "unsupported_schema",
            ),
            (
                "UPDATE catalog.library SET schema_version=4",
                "unsupported_schema",
            ),
            (
                "UPDATE catalog.library SET schema_version=99",
                "unsupported_schema",
            ),
            (
                "UPDATE catalog.storage_layout SET version=99",
                "unsupported_layout",
            ),
            (
                "UPDATE catalog.storage_layout SET layout='unknown'",
                "unsupported_layout",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let library = Library::open(dir.path()).unwrap();
            let c = Control::default();
            library.initialize(&c).unwrap();
            library
                .connect(false, &c)
                .unwrap()
                .execute_batch(mutation)
                .unwrap();
            for readonly in [true, false] {
                assert_eq!(library.connect(readonly, &c).err().unwrap().code, code);
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let c = Control::default();
        let robot = library
            .create_robot("Metadata only", 2026, None, &c)
            .unwrap();
        library
            .connect(false, &c)
            .unwrap()
            .execute_batch("DROP TABLE catalog.raw_columns")
            .unwrap();
        let before = library.discover("robots", None, &c).unwrap();
        assert_eq!(before.rows.len(), 1);
        // Metadata browsing uses the recorded durable publication. Explicit
        // publication validation and repair require the authoritative bindings.
        let conn = library.connect(false, &c).unwrap();
        assert!(super::super::publication::validate_robot(&conn, &robot, &c).is_err());
        drop(conn);
        assert!(library.repair_publication(&c).is_err());
        let after = library.discover("robots", None, &c).unwrap();
        assert_eq!(after.rows, before.rows);
        assert_eq!(after.snapshot_id, before.snapshot_id);
    }
    #[test]
    fn raw_column_validation_rejects_missing_duplicate_and_invalid_bindings() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE SCHEMA catalog; CREATE TABLE catalog.fields(id VARCHAR,robot_id VARCHAR,column_name VARCHAR); CREATE TABLE catalog.raw_columns(field_id VARCHAR,robot_id VARCHAR,ordinal BIGINT); INSERT INTO catalog.fields VALUES ('a','r','f_a'),('b','r','f_b'); INSERT INTO catalog.raw_columns VALUES ('a','r',0),('b','r',1)").unwrap();
        validate_raw_columns(&conn).unwrap();
        for change in [
            "DELETE FROM catalog.raw_columns WHERE field_id='a'",
            "INSERT INTO catalog.raw_columns VALUES ('a','r',2)",
            "INSERT INTO catalog.raw_columns VALUES ('extra','r',2)",
            "UPDATE catalog.raw_columns SET robot_id='other' WHERE field_id='a'",
            "UPDATE catalog.raw_columns SET ordinal=-1 WHERE field_id='a'",
            "UPDATE catalog.raw_columns SET ordinal=NULL WHERE field_id='a'",
            "UPDATE catalog.raw_columns SET ordinal=0",
        ] {
            conn.execute_batch("BEGIN").unwrap();
            conn.execute_batch(change).unwrap();
            assert!(validate_raw_columns(&conn).is_err(), "{change}");
            conn.execute_batch("ROLLBACK").unwrap();
        }
    }

    #[test]
    fn missing_practice_metadata_is_not_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let c = Control::default();
        let robot = library.create_robot("Robot", 2026, None, &c).unwrap();
        let conn = library.connect(false, &c).unwrap();
        conn.execute("INSERT INTO catalog.sessions VALUES ('session',?,'practice',NULL,NULL,NULL,'old.wpilog',1)", [&robot]).unwrap();
        conn.execute_batch("DROP TABLE catalog.practice_metadata")
            .unwrap();
        assert!(library.discover("sessions", None, &c).is_err());
        assert!(
            library
                .update_practice(&robot, "session", "New", &[], &c)
                .is_err()
        );
        assert_eq!(conn.query_row("SELECT count(*) FROM information_schema.tables WHERE table_catalog='lake' AND table_schema='catalog' AND table_name='practice_metadata'", [], |r|r.get::<_,i64>(0)).unwrap(), 0);
    }

    #[test]
    fn extended_paths_keep_absolute_unc_identity() {
        assert_eq!(
            normalize_path(PathBuf::from(r"\\?\UNC\server\share\catalog")),
            PathBuf::from(r"\\server\share\catalog")
        );
        assert_eq!(
            normalize_path(PathBuf::from(r"\\?\C:\catalog")),
            PathBuf::from(r"C:\catalog")
        );
        assert_eq!(
            normalize_path(PathBuf::from(r"\\server\share\catalog")),
            PathBuf::from(r"\\server\share\catalog")
        );
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ManagedStorage {
    pub path: PathBuf,
    pub total_bytes: u64,
    pub skipped_links: u64,
}
pub(crate) fn is_link(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}
pub fn normalize_tags(tags: &[String]) -> Result<Vec<String>> {
    if tags.len() > 32 {
        return Err(Error::new("invalid_arguments", "Use at most 32 tags"));
    }
    let mut normalized = Vec::new();
    for tag in tags {
        let tag = tag.trim().to_lowercase();
        if tag.is_empty()
            || tag.chars().count() > 64
            || tag.chars().any(|c| c.is_control() || c == ',')
        {
            return Err(Error::new(
                "invalid_arguments",
                "Tags require 1â€“64 characters without commas or control characters",
            ));
        }
        normalized.push(tag);
    }
    normalized.sort();
    normalized.dedup();
    Ok(normalized)
}
pub fn sessions_selection() -> String {
    "SELECT s.*, coalesce(m.tags,'[]') AS tags, m.session_id IS NOT NULL AS explicit_name FROM catalog.sessions s LEFT JOIN catalog.practice_metadata m ON s.id=m.session_id".into()
}
#[allow(clippy::too_many_arguments)]
pub fn session_matches(
    search: &str,
    robot: &[String],
    kind: &str,
    event: &str,
    number: &str,
    match_type: &str,
    name: &str,
    tags: &[String],
) -> bool {
    let match_label = match (kind, match_type) {
        ("practice", _) => "Practice",
        (_, "2") => "Qualification",
        (_, "3") => "Elimination",
        _ => "Match",
    };
    format!(
        "{} {kind} {event} {match_label} {number} {name} {}",
        robot.join(" "),
        tags.join(" ")
    )
    .to_lowercase()
    .contains(&search.trim().to_lowercase())
}

/// References are explicit local conventions, never inferred from publication order.
pub(crate) fn validate_session_references(conn: &Connection) -> Result<()> {
    let invalid: i64 = conn.query_row(
        "SELECT count(*) FROM catalog.session_references ref
         WHERE ref.session_id IS NULL OR ref.source_id IS NULL
         OR ref.method IS DISTINCT FROM 'source_reference' OR ref.version IS DISTINCT FROM 1
         OR NOT EXISTS (SELECT 1 FROM catalog.sources src
             JOIN catalog.recordings rec ON rec.id=src.recording_id
             JOIN catalog.sessions sess ON sess.id=rec.session_id AND sess.robot_id=src.robot_id
             WHERE src.id=ref.source_id AND sess.id=ref.session_id
               AND ((src.decoder=? AND src.format_version=256) OR (src.decoder=? AND src.format_version=19)))
         OR (SELECT count(*) FROM catalog.session_references other WHERE other.session_id=ref.session_id)<>1",
        [super::import::DECODER,super::import::HOOT_DECODER], |r| r.get(0),
    )?;
    if invalid != 0 {
        return Err(Error::new(
            "invalid_catalog",
            "Invalid session reference or unsupported reference evidence version. Create a new library and import its original logs.",
        ));
    }
    Ok(())
}

/// Shared snapshot-bound field discovery for CLI and desktop.
pub(crate) fn fields_selection() -> &'static str {
    "SELECT f.*, CASE declared_type WHEN 'boolean' THEN 'BOOLEAN' WHEN 'int64' THEN 'BIGINT' WHEN 'float' THEN 'FLOAT' WHEN 'double' THEN 'DOUBLE' WHEN 'string' THEN 'VARCHAR' WHEN 'json' THEN 'VARCHAR' WHEN 'boolean[]' THEN 'BOOLEAN[]' WHEN 'int64[]' THEN 'BIGINT[]' WHEN 'float[]' THEN 'FLOAT[]' WHEN 'double[]' THEN 'DOUBLE[]' WHEN 'string[]' THEN 'VARCHAR[]' ELSE 'BLOB' END AS logical_type, 'lake.raw.robot_' || f.robot_id AS relation, sc.signal_id FROM catalog.fields f LEFT JOIN catalog.signal_columns sc ON f.column_name='f_' || sc.field_id"
}

#[cfg(test)]
mod reference_tests {
    use super::*;
    #[test]
    fn rejects_duplicate_dangling_and_unsupported_reference_evidence() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE SCHEMA catalog; CREATE TABLE catalog.session_references(session_id VARCHAR,source_id VARCHAR,method VARCHAR,version INTEGER); CREATE TABLE catalog.sources(id VARCHAR,recording_id VARCHAR,robot_id VARCHAR,decoder VARCHAR,format_version INTEGER); CREATE TABLE catalog.sessions(id VARCHAR,robot_id VARCHAR); CREATE TABLE catalog.recordings(id VARCHAR,session_id VARCHAR); INSERT INTO catalog.sessions VALUES ('session','robot'); INSERT INTO catalog.recordings VALUES ('recording','session'); INSERT INTO catalog.session_references VALUES ('session','source','source_reference',1)").unwrap();
        conn.execute(
            "INSERT INTO catalog.sources VALUES ('source','recording','robot',?,256)",
            [super::super::import::DECODER],
        )
        .unwrap();
        validate_session_references(&conn).unwrap();
        for mutation in [
            "UPDATE catalog.session_references SET version=2",
            "UPDATE catalog.session_references SET method='guessed'",
            "UPDATE catalog.session_references SET source_id='missing'",
            "UPDATE catalog.session_references SET session_id='missing'",
            "INSERT INTO catalog.session_references SELECT * FROM catalog.session_references",
            "UPDATE catalog.sources SET decoder='unknown'",
            "UPDATE catalog.sources SET format_version=999",
        ] {
            conn.execute_batch("BEGIN").unwrap();
            conn.execute_batch(mutation).unwrap();
            assert!(validate_session_references(&conn).is_err(), "{mutation}");
            conn.execute_batch("ROLLBACK").unwrap();
        }
    }
}
