//! One DuckDB catalog for a laptop or central log server.
use super::{feedback::FeedbackStore, *};
use duckdb::params;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Write},
};
use wpilog_polars::datalog::DataLogReader;

use duckdb::{Connection, OptionalExt};
use serde::Deserialize;

mod alignment;
mod archive;
mod batches;
mod catalog;
mod clocks;
mod correlation;
mod device_names;
mod device_problems;
mod event;
mod knowledge;
mod match_link;
mod projection;
mod quack;
pub mod scouting;
mod session;
mod structs;
mod summaries;
mod transfer;

pub use alignment::AlignmentRequest;
pub use catalog::Metadata;
pub use projection::{MAX_QUERY_FIELDS, MatchClock, QuerySelection};
pub use quack::{MAX_QUACK_CONNECTIONS, QuackOptions};
pub use transfer::{Remote, UploadStatus};
#[cfg(test)]
pub use {alignment::AlignmentProposal, projection::QueryClock, projection::Timestamps};

pub const MAX_UPLOAD: usize = 128 * 1024 * 1024;
pub const MAX_METADATA: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upload {
    pub robot: String,
    pub team: Option<i32>,
    pub season: Option<i32>,
    #[serde(default)]
    pub session: String,
    pub filename: String,
}

/// One file and all the non-rebuildable data needed to interpret it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub sha256: String,
    pub filename: String,
    pub metadata: Metadata,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Missing,
    Present,
    Conflict(String),
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Receipt {
    pub sha256: String,
    pub session: String,
    pub source_id: String,
    pub observations: i64,
    pub duplicate: bool,
}

/// Read-only details for the library browser. Backups and pushes carry only Entry.
#[derive(Serialize)]
pub struct Recording {
    source_id: String,
    source_label: String,
    session_id: String,
    robot_id: String,
    event: Option<String>,
    event_code: Option<String>,
    match_number: Option<i64>,
    observations: i64,
    duration_us: i64,
    offset_us: Option<i64>,
    reference_source_id: Option<String>,
    alignment_method: Option<String>,
    residual_us: Option<i64>,
    alignment_warning: Option<String>,
    decoder_revision: Option<String>,
    current_revision: &'static str,
    declarations: Option<i64>,
    unsupported_frames: Option<i64>,
    out_of_order_frames: Option<i64>,
    recovered_tail: Option<bool>,
    link: MatchLink,
}

/// How a log relates to its scouting match. The page turns the problem code into text.
#[derive(Serialize)]
struct MatchLink {
    match_key: Option<String>,
    numbered_key: Option<String>,
    problem: Option<String>,
    method: Option<String>,
    error_us: Option<i64>,
    speed_difference_us: Option<i64>,
    wall_delta_us: Option<i64>,
}

pub struct Store {
    conn: Connection,
    spill: Arc<tempfile::TempDir>,
    originals: PathBuf,
}

/// DuckDB's shared budgets for the importer, HTTP readers and Quack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DatabaseOptions {
    pub threads: u16,
    pub memory_mib: u32,
    pub spill_mib: u32,
}

impl Default for DatabaseOptions {
    fn default() -> Self {
        Self {
            threads: 4,
            memory_mib: 512,
            spill_mib: 512,
        }
    }
}

/// SQL requests use their own connection and see a single committed snapshot.
pub struct Reader {
    conn: Connection,
    _spill: Arc<tempfile::TempDir>,
}

impl Reader {
    pub fn query(&self, sql: &str) -> Result<query::QueryResult> {
        let tx = self.conn.unchecked_transaction()?;
        let version: i64 = tx.query_row("SELECT revision FROM server_state", [], |r| r.get(0))?;
        query::execute(
            &tx,
            &version.to_string(),
            sql,
            &Control::new(Duration::from_secs(20)),
            id(),
        )
    }
}

fn log_format(filename: &str) -> Result<&'static str> {
    if filename.len() > 256
        || filename.contains(['/', '\\'])
        || filename.chars().any(char::is_control)
    {
        return Err(Error::new(
            "invalid_upload",
            "Provide a file name without a path, up to 256 bytes.",
        ));
    }
    match Path::new(filename).extension().and_then(|s| s.to_str()) {
        Some(s) if s.eq_ignore_ascii_case("wpilog") => Ok("wpilog"),
        Some(s) if s.eq_ignore_ascii_case("hoot") => Ok("hoot"),
        _ => Err(Error::new(
            "invalid_upload",
            "Choose a .wpilog or .hoot file.",
        )),
    }
}

fn digest(bytes: &[u8]) -> Result<String> {
    if bytes.is_empty() || bytes.len() > MAX_UPLOAD {
        return Err(Error::new(
            "invalid_upload",
            "Choose a nonempty log up to 128 MiB.",
        ));
    }
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

impl Entry {
    fn validate(&self) -> Result<()> {
        if self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(Error::new(
                "invalid_upload",
                "Expected a lowercase SHA-256 digest.",
            ));
        }
        log_format(&self.filename)?;
        Ok(())
    }

    fn path(&self, originals: &Path) -> Result<PathBuf> {
        self.validate()?;
        Ok(originals.join(format!("{}.{}", self.sha256, log_format(&self.filename)?)))
    }

    fn verify(&self, bytes: &[u8]) -> Result<()> {
        if digest(bytes)? != self.sha256 {
            return Err(Error::new(
                "hash_mismatch",
                "The log does not match its SHA-256 digest. Check the original and try again.",
            ));
        }
        Ok(())
    }
}

impl Store {
    #[cfg(test)]
    pub fn open(root: &Path) -> Result<Self> {
        Self::open_with_options(root, DatabaseOptions::default())
    }

    pub fn open_with_options(root: &Path, options: DatabaseOptions) -> Result<Self> {
        Self::initialize(root, options, None)
    }

    fn initialize(
        root: &Path,
        options: DatabaseOptions,
        quack: Option<QuackOptions>,
    ) -> Result<Self> {
        let DatabaseOptions {
            threads,
            memory_mib,
            spill_mib,
        } = options;
        if !(1..=1024).contains(&threads) || memory_mib == 0 || spill_mib == 0 {
            return Err(Error::new(
                "invalid_arguments",
                "Choose 1–1024 threads and positive memory and spill limits in MiB.",
            ));
        }
        check_data_directory(root)?;
        let originals = root.join("originals");
        std::fs::create_dir_all(&originals)?;
        let spill = Arc::new(tempfile::tempdir_in(root)?);
        let path = root.join(DATABASE_FILE);
        let exists = path.exists();
        let mut conn = Connection::open(path)?;
        conn.execute_batch(&format!(
            "SET threads={threads}; SET memory_limit='{memory_mib}MiB'; SET temp_directory={};
             SET max_temp_directory_size='{spill_mib}MiB'; SET autoinstall_known_extensions=false;
             SET autoload_known_extensions=false; SET allow_persistent_secrets=false;",
            path_sql(spill.path())
        ))?;
        if exists {
            let version = conn.query_row("SELECT schema_version FROM server_state", [], |r| {
                r.get::<_, i32>(0)
            });
            if !matches!(version, Ok(2)) {
                return Err(Error::new(
                    "invalid_directory",
                    "Unrecognized log database. Start in a new directory or restore a backup.",
                ));
            }
        }
        let tx = conn.transaction()?;
        if !exists {
            tx.execute_batch(
                "CREATE TABLE server_state(schema_version INTEGER, revision BIGINT);
                INSERT INTO server_state VALUES (2,0);",
            )?;
        }
        tx.execute_batch(include_str!("store/schema.sql"))?;
        tx.execute_batch(include_str!("store/scouting.sql"))?;
        transfer::initialize(&tx)?;
        index_hoot_headers(&tx, &originals)?;
        alignment::backfill(&tx)?;
        summaries::fill_missing(&tx)?;
        event::refresh(&tx, None)?;
        scouting::fill_clocks(&tx)?;
        match_link::fill_missing(&tx)?;
        device_problems::fill_missing(&tx)?;
        tx.commit()?;
        // Leave a valid, reopenable store if an optional extension is missing.
        if let Some(options) = quack {
            quack::configure(&conn, options)?;
        }
        conn.execute_batch("SET enable_external_access=false; SET lock_configuration=true;")?;
        Ok(Self {
            conn,
            spill,
            originals,
        })
    }

    pub fn video_dir(&self) -> PathBuf {
        self.originals.with_file_name("videos")
    }

    pub fn feedback(&self) -> FeedbackStore {
        FeedbackStore::new(self.originals.parent().unwrap_or(Path::new("")))
    }

    pub fn reader(&self) -> Result<Reader> {
        Ok(Reader {
            conn: self.conn.try_clone()?,
            _spill: self.spill.clone(),
        })
    }

    pub fn entries(&self) -> Result<Vec<Entry>> {
        catalog::entries(&self.conn)
    }

    pub fn edit(&mut self, mut entry: Entry, expected: &Metadata) -> Result<Entry> {
        if let Some(code) = &mut entry.metadata.event_code {
            code.make_ascii_lowercase();
        }
        entry.validate()?;
        let source = file_id(&entry.sha256);
        let tx = self.conn.transaction()?;
        let filename = tx
            .query_row(
                "SELECT filename FROM source_files WHERE sha256=?",
                [&entry.sha256],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .ok_or_else(|| Error::new("not_found", "Log not found. Reload the catalog."))?;
        if filename != entry.filename || catalog::read(&tx, &source)? != *expected {
            return Err(Error::new(
                "assignment_conflict",
                "Log details changed. Reload the catalog and review your edits.",
            ));
        }
        catalog::edit(&tx, &source, &entry.metadata)?;
        if entry.metadata.event != expected.event
            || entry.metadata.event_code != expected.event_code
            || entry.metadata.date != expected.date
        {
            event::refresh(&tx, Some(&source))?;
        }
        match_link::recompute_source(&tx, &source)?;
        let metadata = catalog::read(&tx, &source)?;
        tx.execute_batch("UPDATE server_state SET revision=revision+1")?;
        tx.commit()?;
        Ok(Entry { metadata, ..entry })
    }

    pub fn upload(&mut self, upload: Upload, bytes: &[u8]) -> Result<Receipt> {
        log_format(&upload.filename)?;
        let sha256 = digest(bytes)?;
        let mut metadata = Metadata {
            robot: upload.robot.trim().to_owned(),
            team: upload.team,
            season: upload.season,
            session: upload.session.trim().to_owned(),
            ..Metadata::default()
        };
        if metadata.session.is_empty() {
            // Re-uploading a renamed file must keep its original assignment.
            let existing = self
                .conn
                .query_row(
                    "SELECT session FROM sources WHERE sha256=?",
                    [&sha256],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if let Some(session) = existing {
                metadata.session = session;
            } else {
                // Decode once. The last recorded match details determine the name.
                return self.insert_new(
                    Entry {
                        sha256,
                        filename: upload.filename,
                        metadata,
                    },
                    bytes,
                );
            }
        }
        let metadata = catalog::defaults(&self.conn, metadata)?;
        self.import(
            Entry {
                sha256,
                filename: upload.filename,
                metadata,
            },
            bytes,
        )
    }

    pub fn receive(&mut self, entry: Entry, bytes: &[u8]) -> Result<Receipt> {
        entry.verify(bytes)?;
        self.import(entry, bytes)
    }

    /// An offer is advisory. The receiving side repeats it under the writer lock.
    pub fn decide(&self, entry: &Entry) -> Result<Decision> {
        entry.validate()?;
        let existing = self
            .conn
            .query_row(
                "SELECT source_id,format FROM source_files WHERE sha256=?",
                [&entry.sha256],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((source, format)) = existing {
            let meta = catalog::read(&self.conn, &source)?;
            if meta != entry.metadata || format != log_format(&entry.filename)? {
                return Ok(Decision::Conflict(format!(
                    "This log already belongs to {} / {}. Review its file type, assignment and metadata.",
                    meta.robot, meta.session
                )));
            }
            if entry.path(&self.originals)?.is_file() {
                return Ok(Decision::Present);
            }
        }
        match catalog::check(&self.conn, &entry.metadata) {
            Err(e) if e.code == "assignment_conflict" => Ok(Decision::Conflict(e.message)),
            Err(e) => Err(e),
            Ok(()) => Ok(Decision::Missing),
        }
    }

    fn original(&self, entry: &Entry) -> Result<Vec<u8>> {
        archive::read_original(&self.originals, entry)
    }

    fn import(&mut self, entry: Entry, bytes: &[u8]) -> Result<Receipt> {
        let source_id = file_id(&entry.sha256);
        let decision = self.decide(&entry)?;
        if let Decision::Conflict(message) = decision {
            return Err(Error::new("assignment_conflict", message));
        }
        let dest = entry.path(&self.originals)?;
        let existing = self
            .conn
            .query_row(
                "SELECT observations FROM source_files WHERE sha256=?",
                [&entry.sha256],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        if let Some(observations) = existing {
            if !dest.exists() {
                save_original(&self.originals, &dest, bytes)?;
            }
            return Ok(Receipt {
                sha256: entry.sha256,
                session: entry.metadata.session,
                source_id,
                observations,
                duplicate: true,
            });
        }
        self.insert_new(entry, bytes)
    }

    /// Rebuild only derived rows. Readers see the previous complete revision until commit.
    pub fn reprocess(&mut self, sha256: &str) -> Result<Receipt> {
        let filename = self
            .conn
            .query_row(
                "SELECT filename FROM source_files WHERE sha256=?",
                [sha256],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| Error::new("not_found", "Log not found. Reload the library."))?;
        let source_id = file_id(sha256);
        let entry = Entry {
            filename,
            sha256: sha256.to_owned(),
            metadata: catalog::read(&self.conn, &source_id)?,
        };
        let bytes = self.original(&entry).map_err(|e| {
            Error::new(
                e.code.as_str(),
                format!(
                    "Cannot verify the saved log. Check the original file. {}",
                    e.message
                ),
            )
        })?;
        let format = log_format(&entry.filename)?;
        let tx = self.conn.transaction()?;
        if format == "hoot" {
            for sql in [
                "DELETE FROM telemetry.hoot_strings WHERE string_key IN (SELECT string_key FROM telemetry.string_keys WHERE source_id=?)",
                "DELETE FROM telemetry.string_keys WHERE source_id=?",
                "DELETE FROM hoot_headers WHERE source_id=?",
            ] {
                tx.execute(sql, [&source_id])?;
            }
        }
        for sql in [
            "DELETE FROM telemetry.hoot_doubles WHERE field_key IN (SELECT field_key FROM telemetry.double_fields WHERE source_id=?)",
            "DELETE FROM telemetry.double_fields WHERE source_id=?",
            "DELETE FROM telemetry.samples WHERE source_id=?",
            "DELETE FROM telemetry.field_stats WHERE source_id=?",
            "DELETE FROM telemetry.device_periods WHERE source_id=?",
            "DELETE FROM telemetry.device_scans WHERE source_id=?",
            "DELETE FROM telemetry.device_names WHERE source_id=?",
            "DELETE FROM fields WHERE source_id=?",
            "DELETE FROM import_diagnostics WHERE source_id=?",
        ] {
            tx.execute(sql, [&source_id])?;
        }
        let stats = decode(&tx, &source_id, format, &bytes)?;
        tx.execute(
            "UPDATE source_files SET raw_event=?, match_type=?, raw_match_number=?, observations=?,
             start_us=?, end_us=? WHERE source_id=?",
            params![
                stats.identity.event,
                stats.identity.kind,
                stats.identity.number,
                stats.count,
                stats.start,
                stats.end,
                source_id
            ],
        )?;
        finish_decode(&tx, &source_id, &entry, &stats)?;
        tx.commit()?;
        Ok(Receipt {
            source_id,
            sha256: entry.sha256,
            session: entry.metadata.session,
            observations: stats.count,
            duplicate: false,
        })
    }

    fn insert_new(&mut self, mut entry: Entry, bytes: &[u8]) -> Result<Receipt> {
        let source_id = file_id(&entry.sha256);
        let format = log_format(&entry.filename)?;
        let dest = entry.path(&self.originals)?;
        let tx = self.conn.transaction()?;
        let stats = decode(&tx, &source_id, format, bytes)?;
        tx.execute(
            "INSERT INTO source_files (source_id,sha256,filename,format,raw_event,match_type,
             raw_match_number,observations,start_us,end_us) VALUES (?,?,?,?,?,?,?,?,?,?)",
            params![
                source_id,
                entry.sha256,
                entry.filename,
                format,
                stats.identity.event,
                stats.identity.kind,
                stats.identity.number,
                stats.count,
                stats.start,
                stats.end
            ],
        )?;
        if entry.metadata.session.is_empty() {
            entry.metadata.session = session::choose(&tx, &source_id, &entry, &stats)?;
            entry.metadata = catalog::defaults(&tx, entry.metadata)?;
        }
        catalog::insert(&tx, &source_id, &entry.metadata)?;
        finish_decode(&tx, &source_id, &entry, &stats)?;
        // A failed commit can leave a reusable original, never a row without its file.
        if dest.exists() {
            archive::read_original(&self.originals, &entry)?;
        } else {
            save_original(&self.originals, &dest, bytes)?;
        }
        tx.commit()?;
        Ok(Receipt {
            sha256: entry.sha256,
            session: entry.metadata.session,
            source_id,
            observations: stats.count,
            duplicate: false,
        })
    }
}

fn decode(tx: &Connection, source_id: &str, format: &str, bytes: &[u8]) -> Result<Stats> {
    let c = Control::default();
    let stats = if format == "wpilog" {
        batches::write_wpilog(tx, source_id, bytes, &c)?
    } else {
        batches::write_hoot(tx, source_id, bytes, &c)?
    };
    if stats.count == 0 || stats.end == i64::MAX {
        return Err(Error::new(
            "decode",
            "No usable samples found. Check the file and recording format.",
        ));
    }
    Ok(stats)
}

fn finish_decode(tx: &Connection, source_id: &str, entry: &Entry, stats: &Stats) -> Result<()> {
    event::store(
        tx,
        source_id,
        &entry.filename,
        stats.identity.event.as_deref(),
        stats.recorded_us,
        &entry.metadata,
    )?;
    alignment::recompute(tx, source_id)?;
    summaries::insert(tx, source_id)?;
    match_link::recompute_source(tx, source_id)?;
    device_problems::insert(tx, source_id)?;
    let session: String = tx.query_row(
        "SELECT session_id FROM alignments WHERE source_id=?",
        [source_id],
        |r| r.get(0),
    )?;
    device_names::refresh(tx, &session)?;
    tx.execute_batch("UPDATE server_state SET revision=revision+1")?;
    Ok(())
}

fn save_original(dir: &Path, dest: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(dest).map_err(|e| e.error)?;
    Ok(())
}

#[derive(Default)]
struct Stats {
    identity: MatchIdentity,
    /// Wall clock at log time zero.
    recorded_us: Option<i64>,
    count: i64,
    start: i64,
    end: i64,
}

fn save_hoot_header(
    conn: &Connection,
    source: &str,
    header: &hoot_polars::HootHeader,
) -> Result<()> {
    let label = header.source.trim();
    let epoch = event::epoch_us(header.start_time_unix_seconds as i64);
    conn.execute(
        "INSERT INTO hoot_headers VALUES (?, ?, ?)",
        params![
            source,
            if label.is_empty() { "default" } else { label },
            epoch
        ],
    )?;
    Ok(())
}

// Backfill only the fixed header. A missing original can be supplied again later.
fn index_hoot_headers(conn: &Connection, originals: &Path) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT f.source_id, f.sha256 FROM source_files f
         ANTI JOIN hoot_headers h USING(source_id) WHERE f.format='hoot'",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let hash: String = row.get(1)?;
        let path = originals.join(format!("{hash}.hoot"));
        let mut bytes = [0; hoot_polars::header::HEADER_LEN];
        if hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && path.symlink_metadata().is_ok_and(|m| m.is_file())
            && File::open(path)
                .and_then(|mut f| f.read_exact(&mut bytes))
                .is_ok()
            && let Ok(header) = hoot_polars::HootHeader::parse(&bytes)
        {
            save_hoot_header(conn, &row.get::<_, String>(0)?, &header)?;
        }
    }
    Ok(())
}

fn file_id(digest: &str) -> String {
    derived_id(&["file", digest])
}

fn payload_column(declared: &str) -> &'static str {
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

#[test]
fn failed_redecode_rolls_back_removed_rows() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let bytes = include_bytes!("../../tests/fixtures/synthetic-two-double.hoot");
    let receipt = db
        .upload(
            Upload {
                robot: "Hawk".into(),
                team: None,
                season: None,
                session: "Q1".into(),
                filename: "test.hoot".into(),
            },
            bytes,
        )
        .unwrap();
    // Simulate a new decoder rejecting a previously accepted format. The bytes
    // still pass the digest check, so failure happens after deleting old fields.
    std::fs::write(
        db.originals.join(format!("{}.wpilog", receipt.sha256)),
        bytes,
    )
    .unwrap();
    db.conn
        .execute_batch("UPDATE source_files SET filename='bad.wpilog'")
        .unwrap();
    let reader = db.reader().unwrap();
    let sql = "SELECT name, value_double FROM records ORDER BY source_sequence";
    let before = reader.query(sql).unwrap();
    let stats = "SELECT sample_count, mean_value FROM signal_summaries";
    let before_stats = reader.query(stats).unwrap();
    assert_eq!(before_stats.rows.len(), 1);
    assert_eq!(db.reprocess(&receipt.sha256).unwrap_err().code, "decode");
    let after = reader.query(sql).unwrap();
    assert_eq!(after.rows, before.rows);
    assert_eq!(reader.query(stats).unwrap().rows, before_stats.rows);
    assert_eq!(after.snapshot_id, before.snapshot_id);
    assert_eq!(
        reader
            .query("SELECT count(*) FROM import_diagnostics")
            .unwrap()
            .rows[0][0],
        "1"
    );
}

#[test]
fn time_range_joins_fit_in_memory_and_oversized_queries_say_what_to_do() {
    let dir = tempfile::tempdir().unwrap();
    let options = DatabaseOptions {
        threads: 2,
        memory_mib: 128,
        spill_mib: 64,
    };
    let db = Store::open_with_options(dir.path(), options).unwrap();
    // With this many recordings, DuckDB expects few samples in each one. If
    // names join after the samples, it hashes all 1.5 million rows.
    db.conn
        .execute_batch(
            "INSERT INTO robots VALUES ('r','Hawk',2713,2026);
             INSERT INTO sessions(session_id,robot_id,session) VALUES ('s','r','Q1');
             INSERT INTO source_files SELECT 'a'||i, 'sha'||i, 'a.hoot', 'hoot', NULL, NULL, NULL,
                1500000, 0, 1500000 FROM range(30) t(i);
             INSERT INTO alignments(source_id,session_id,offset_us) SELECT 'a'||i, 's', 5 FROM range(30) t(i);
             INSERT INTO fields SELECT md5(s||'_'||i), 'a'||s, 'signal_'||i, 'double', NULL, NULL, NULL
                FROM range(30) a(s), range(500) t(i);
             INSERT INTO telemetry.double_fields SELECT s*500+i, 'a'||s, md5(s||'_'||i)
                FROM range(30) a(s), range(500) t(i);
             INSERT INTO telemetry.hoot_doubles SELECT i%500, i, i, i FROM range(1500000) t(i);
             INSERT INTO telemetry.samples(source_id,field_id,source_sequence,source_time_us,value_boolean)
                SELECT 'a0', md5('0_'||i%500), i, i, true FROM range(10000) t(i);",
        )
        .unwrap();
    let reader = db.reader().unwrap();
    let ranges = "WITH p(mode, a, b) AS (VALUES ('auto', 5, 750005), ('teleop', 750005, 1500005))
        SELECT p.mode, r.name, count(r.value_double), max(r.value_double) FROM records r
        JOIN p ON r.session_time_us >= p.a AND r.session_time_us < p.b
        WHERE r.source_id='a0' AND r.name IN ('signal_1','signal_2') GROUP BY ALL ORDER BY ALL";
    let expected = serde_json::json!([
        ["auto", "signal_1", "1500", 749501.0],
        ["auto", "signal_2", "1500", 749502.0],
        ["teleop", "signal_1", "1500", 1499501.0],
        ["teleop", "signal_2", "1500", 1499502.0]
    ]);
    assert_eq!(
        serde_json::json!(reader.query(ranges).unwrap().rows),
        expected
    );
    let error = reader
        .query("SELECT list(concat(field_id, field_id, field_id, field_id)) FROM records")
        .unwrap_err();
    assert_eq!(error.code, "query_too_large");
    assert!(!error.message.contains("SET "), "{}", error.message);
    assert_eq!(
        serde_json::json!(reader.query(ranges).unwrap().rows),
        expected
    );
}

#[test]
fn readers_share_the_configured_duckdb_limits() {
    let dir = tempfile::tempdir().unwrap();
    let options = DatabaseOptions {
        threads: 2,
        memory_mib: 128,
        spill_mib: 64,
    };
    let db = Store::open_with_options(dir.path(), options).unwrap();
    let reader = db.reader().unwrap();
    for conn in [&db.conn, &reader.conn] {
        let settings: (i64, String, String) = conn
            .query_row(
                "SELECT current_setting('threads'), current_setting('memory_limit'),
                        current_setting('max_temp_directory_size')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(settings, (2, "128.0 MiB".into(), "64.0 MiB".into()));
    }
}
