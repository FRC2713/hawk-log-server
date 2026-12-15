//! Versioned logical archives. Only quoted identifiers and trusted SQL templates are executed.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
};

const FORMAT: u32 = 6;
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct FileEntry {
    path: String,
    bytes: u64,
    sha256: String,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    schema: String,
    name: String,
    columns: Vec<(String, String)>,
    rows: i64,
    file: FileEntry,
}
/// History recovery, SQL contract and SQL generator versions.
const PUBLIC_VERSIONS: (u32, u32, u32) = (
    1,
    publication::CONTRACT_VERSION as u32,
    publication::GENERATOR_VERSION as u32,
);
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format_version: u32,
    schema_version: i64,
    public_versions: (u32, u32, u32),
    runtime: String,
    library_id: String,
    modified_sequence: i64,
    tables: Vec<Table>,
    originals: Vec<FileEntry>,
    history_recovery: Vec<FileEntry>,
}
#[derive(Debug, Serialize)]
pub struct ArchiveOutcome {
    pub status: String,
    pub path: PathBuf,
    pub library_id: String,
    pub modified_sequence: i64,
    pub tables: usize,
    pub originals: usize,
}
fn invalid(message: impl ToString) -> Error {
    Error::new("invalid_backup", message)
}
pub(super) fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
fn relation(schema: &str, name: &str) -> String {
    format!("lake.{}.{}", ident(schema), ident(name))
}
fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\' | ':'))
}
fn linked(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        m.file_type().is_symlink()
    }
}
pub(super) fn regular(path: &Path, directory: bool) -> Result<()> {
    let m = fs::symlink_metadata(path)?;
    if linked(&m) || if directory { !m.is_dir() } else { !m.is_file() } {
        return Err(invalid(
            "Archive paths must be ordinary files and directories, without links",
        ));
    }
    Ok(())
}
pub(super) fn safe_file(root: &Path, path: &str, folder: &str) -> Result<PathBuf> {
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() != 2
        || parts[0] != folder
        || parts[1].is_empty()
        || !parts[1]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
        || parts[1] == "."
        || parts[1] == ".."
    {
        return Err(invalid("Unsafe archive path"));
    }
    regular(root, true)?;
    regular(&root.join(folder), true)?;
    let p = root.join(path);
    regular(&p, false)?;
    Ok(p)
}
pub(super) fn digest(path: &Path, copy: Option<&Path>, c: &Control) -> Result<(u64, String)> {
    regular(path, false)?;
    let mut input = File::open(path)?;
    let mut output = copy
        .map(|p| OpenOptions::new().write(true).create_new(true).open(p))
        .transpose()?;
    let mut hash = Sha256::new();
    let mut bytes = 0u64;
    let mut buffer = [0u8; 65536];
    loop {
        c.check()?;
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        bytes += n as u64;
        if let Some(out) = &mut output {
            out.write_all(&buffer[..n])?;
        }
    }
    if let Some(out) = output {
        out.sync_all()?;
    }
    c.check()?;
    Ok((bytes, format!("{:x}", hash.finalize())))
}
fn verify(
    root: &Path,
    entry: &FileEntry,
    folder: &str,
    copy: Option<&Path>,
    c: &Control,
) -> Result<()> {
    let path = safe_file(root, &entry.path, folder)?;
    if fs::metadata(&path)?.len() != entry.bytes {
        return Err(invalid("Archive file length mismatch"));
    }
    let (bytes, hash) = digest(&path, copy, c)?;
    if bytes != entry.bytes || hash != entry.sha256 {
        return Err(invalid("Archive file hash mismatch"));
    }
    Ok(())
}
pub(super) fn tables(conn: &duckdb::Connection) -> Result<Vec<(String, String)>> {
    Ok(conn.prepare("SELECT table_schema,table_name FROM information_schema.tables WHERE table_catalog='lake' AND table_type='BASE TABLE' ORDER BY table_schema,table_name")?.query_map([],|r|Ok((r.get(0)?,r.get(1)?)))?.collect::<std::result::Result<Vec<_>,_>>()?)
}
pub(super) fn columns(conn: &duckdb::Connection, selection: &str) -> Result<Vec<(String, String)>> {
    Ok(conn
        .prepare(&format!("DESCRIBE {selection}"))?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?)
}
fn identity(conn: &duckdb::Connection) -> Result<(String, i64, i64)> {
    let count: i64 = conn.query_row("SELECT count(*) FROM lake.catalog.library", [], |r| {
        r.get(0)
    })?;
    if count != 1 {
        return Err(invalid("Expected exactly one library identity"));
    }
    let result = conn.query_row(
        "SELECT id,schema_version,modified_sequence FROM lake.catalog.library",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if result.1 != storage::SCHEMA_VERSION {
        return Err(Error::new(
            "incompatible_backup",
            "This archive uses an unsupported library format",
        ));
    }
    Ok(result)
}
pub(super) fn validate_telemetry(conn: &duckdb::Connection, c: &Control) -> Result<()> {
    super::mappings::validate_mappings(conn)?;
    super::names::validate(conn)?;
    super::knowledge::validate(conn)?;
    super::history::validate(conn)?;
    let descriptor = conn
        .prepare("SELECT layout,version FROM catalog.storage_layout")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if descriptor != vec![("typed_payload".into(), 1)] {
        return Err(invalid("Invalid storage layout descriptor"));
    }

    let available: BTreeSet<_> = tables(conn)?.into_iter().collect();
    let robots = conn
        .prepare("SELECT id FROM lake.catalog.robots")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for robot in robots {
        c.check()?;
        let table = format!("robot_{robot}");
        if robot.len() != 32
            || !robot.bytes().all(|b| b.is_ascii_hexdigit())
            || !available.contains(&("telemetry".into(), table.clone()))
        {
            return Err(invalid("Missing telemetry table or invalid robot binding"));
        }
        let physical = columns(
            conn,
            &format!("SELECT * FROM {}", relation("telemetry", &table)),
        )?;

        let expected = [
            ("source_id", "VARCHAR"),
            ("field_id", "VARCHAR"),
            ("source_sequence", "BIGINT"),
            ("source_time_us", "BIGINT"),
            ("value_boolean", "BOOLEAN"),
            ("value_bigint", "BIGINT"),
            ("value_float", "FLOAT"),
            ("value_double", "DOUBLE"),
            ("value_varchar", "VARCHAR"),
            ("value_blob", "BLOB"),
            ("value_boolean_list", "BOOLEAN[]"),
            ("value_bigint_list", "BIGINT[]"),
            ("value_float_list", "FLOAT[]"),
            ("value_double_list", "DOUBLE[]"),
            ("value_varchar_list", "VARCHAR[]"),
        ];
        if physical
            .iter()
            .map(|(name, kind)| (name.as_str(), kind.as_str()))
            .ne(expected)
        {
            return Err(invalid("Invalid typed payload layout"));
        }
        let payloads = [
            "boolean",
            "bigint",
            "float",
            "double",
            "varchar",
            "blob",
            "boolean_list",
            "bigint_list",
            "float_list",
            "double_list",
            "varchar_list",
        ];
        let populated = payloads
            .iter()
            .map(|p| format!("CAST(t.value_{p} IS NOT NULL AS INTEGER)"))
            .collect::<Vec<_>>()
            .join("+");
        let matches_type = "CASE f.declared_type WHEN 'boolean' THEN t.value_boolean IS NOT NULL WHEN 'int64' THEN t.value_bigint IS NOT NULL WHEN 'float' THEN t.value_float IS NOT NULL WHEN 'double' THEN t.value_double IS NOT NULL WHEN 'string' THEN t.value_varchar IS NOT NULL WHEN 'json' THEN t.value_varchar IS NOT NULL WHEN 'boolean[]' THEN t.value_boolean_list IS NOT NULL WHEN 'int64[]' THEN t.value_bigint_list IS NOT NULL WHEN 'float[]' THEN t.value_float_list IS NOT NULL WHEN 'double[]' THEN t.value_double_list IS NOT NULL WHEN 'string[]' THEN t.value_varchar_list IS NOT NULL ELSE t.value_blob IS NOT NULL END";
        let malformed:i64=conn.query_row(&format!("SELECT count(*) FROM {} t WHERE t.source_sequence IS NULL OR t.source_sequence<0 OR t.source_time_us IS NULL OR ({populated})<>1 OR NOT EXISTS (SELECT 1 FROM catalog.sources s JOIN catalog.fields f ON f.source_id=s.id AND f.robot_id=s.robot_id WHERE s.id=t.source_id AND f.id=t.field_id AND s.robot_id={} AND ({matches_type}))",relation("telemetry",&table),literal(&robot)),[],|r|r.get(0))?;
        if malformed != 0 {
            return Err(invalid(
                "Invalid observation payload or source/field/robot binding",
            ));
        }

        for (name, data_type) in [
            ("source_id", "VARCHAR"),
            ("source_sequence", "BIGINT"),
            ("source_time_us", "BIGINT"),
        ] {
            if !physical
                .iter()
                .any(|column| column.0 == name && column.1 == data_type)
            {
                return Err(invalid("Missing or incompatible telemetry base column"));
            }
        }
    }
    identity(conn)?;
    let physical_binding =
        " OR NOT regexp_full_match(f.id,'[0-9a-fA-F]{32}') OR f.declared_type IS NULL";
    let invalid_fields: i64 = conn.query_row(
        &format!("SELECT count(*) FROM lake.catalog.fields f
         WHERE f.id IS NULL OR f.column_name IS NULL OR NOT regexp_full_match(f.column_name,'f_[0-9a-fA-F]{{32}}')
         OR NOT EXISTS (SELECT 1 FROM lake.catalog.robots r WHERE r.id=f.robot_id)
         OR NOT EXISTS (SELECT 1 FROM lake.catalog.sources s WHERE s.id=f.source_id AND s.robot_id=f.robot_id)
         {physical_binding}"),
        [],
        |r| r.get(0),
    )?;
    if invalid_fields != 0 {
        return Err(invalid(
            "Missing or incompatible telemetry field-column binding",
        ));
    }
    storage::validate_raw_columns(conn)?;
    storage::validate_signal_registry(conn)?;
    storage::validate_session_references(conn)?;
    super::alignment::validate(conn)?;
    let duplicates: i64 = conn.query_row(
        "SELECT count(*) FROM (SELECT id FROM catalog.fields GROUP BY id HAVING count(*)<>1)",
        [],
        |r| r.get(0),
    )?;
    if duplicates != 0 {
        return Err(invalid("Duplicate field identity"));
    }
    for (schema, table) in &available {
        if schema == "telemetry" {
            let known: i64 = conn.query_row(
                "SELECT count(*) FROM catalog.robots WHERE 'robot_' || id=?",
                [table],
                |r| r.get(0),
            )?;
            if known != 1 {
                return Err(invalid("Unbound telemetry table"));
            }
        }
    }
    Ok(())
}
pub(super) fn runtime(conn: &duckdb::Connection) -> Result<String> {
    let version: (String, String) =
        conn.query_row("PRAGMA version", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let sqlite: String = conn.query_row(
        "SELECT * FROM sqlite_query('__ducklake_metadata_lake', 'SELECT sqlite_source_id()')",
        [],
        |r| r.get(0),
    )?;
    let extensions:Vec<(String,String)>=conn.prepare("SELECT extension_name,extension_version FROM duckdb_extensions() WHERE loaded AND extension_name IN ('ducklake','sqlite_scanner') ORDER BY extension_name")?.query_map([],|r|Ok((r.get(0)?,r.get(1)?)))?.collect::<std::result::Result<_,_>>()?;
    serde_json::to_string(&(version, sqlite, extensions)).map_err(invalid)
}
fn originals(conn: &duckdb::Connection) -> Result<Vec<FileEntry>> {
    let invalid_binding:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM lake.catalog.sources s ANTI JOIN lake.catalog.files f USING(sha256)) OR EXISTS(SELECT 1 FROM lake.catalog.files GROUP BY sha256 HAVING count(*)>1)",[],|r|r.get(0))?;
    if invalid_binding {
        return Err(invalid("Missing or duplicate file identity"));
    }
    let mut statement = conn.prepare(
        "SELECT retained_path,byte_length,sha256 FROM lake.catalog.files ORDER BY retained_path",
    )?;
    let mut out = Vec::new();
    for row in statement.query_map([], |r| {
        Ok(storage::Original {
            path: r.get(0)?,
            byte_length: r.get(1)?,
            sha256: r.get(2)?,
        })
    })? {
        let original = row?;
        original.checked_path().map_err(invalid)?;
        out.push(FileEntry {
            path: original.path,
            bytes: original.byte_length as u64,
            sha256: original.sha256,
        });
    }
    Ok(out)
}
// The parent must already exist: this avoids creating user-visible partial destination trees.
fn destination(path: &Path) -> Result<PathBuf> {
    if fs::symlink_metadata(path).is_ok() {
        return Err(Error::new(
            "destination_exists",
            "Destination already exists",
        ));
    }
    let absolute = std::path::absolute(path)?;
    let parent = absolute
        .parent()
        .ok_or_else(|| invalid("Destination needs a parent"))?;
    let parent = storage::normalize_path(fs::canonicalize(parent)?);
    let name = absolute
        .file_name()
        .ok_or_else(|| invalid("Destination needs a name"))?;
    Ok(parent.join(name))
}
struct Stage(PathBuf);
impl Stage {
    fn new(destination: &Path) -> Result<Self> {
        let p = destination
            .parent()
            .unwrap()
            .join(format!(".hawk-archive-{}", id()));
        #[allow(unused_mut)]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&p)?;
        Ok(Self(p))
    }
    fn publish(&self, destination: &Path, c: &Control) -> Result<()> {
        c.check()?;
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            let from: Vec<u16> = self.0.as_os_str().encode_wide().chain(Some(0)).collect();
            let to: Vec<u16> = destination
                .as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect();
            if unsafe {
                windows_sys::Win32::Storage::FileSystem::MoveFileExW(from.as_ptr(), to.as_ptr(), 0)
            } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            unsafe extern "C" {
                fn renameat2(
                    oldfd: i32,
                    old: *const std::ffi::c_char,
                    newfd: i32,
                    new: *const std::ffi::c_char,
                    flags: u32,
                ) -> i32;
            }
            let from = std::ffi::CString::new(self.0.as_os_str().as_bytes()).map_err(invalid)?;
            let to = std::ffi::CString::new(destination.as_os_str().as_bytes()).map_err(invalid)?;
            if unsafe { renameat2(-100, from.as_ptr(), -100, to.as_ptr(), 1) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::ffi::OsStrExt;
            unsafe extern "C" {
                fn renamex_np(
                    old: *const std::ffi::c_char,
                    new: *const std::ffi::c_char,
                    flags: u32,
                ) -> i32;
            }
            let from = std::ffi::CString::new(self.0.as_os_str().as_bytes()).map_err(invalid)?;
            let to = std::ffi::CString::new(destination.as_os_str().as_bytes()).map_err(invalid)?;
            if unsafe { renamex_np(from.as_ptr(), to.as_ptr(), 4) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            return Err(Error::new(
                "unsupported_platform",
                "Atomic no-replace publication unavailable",
            ));
        }
        Ok(())
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Library {
    pub fn backup(&self, path: impl AsRef<Path>, c: &Control) -> Result<ArchiveOutcome> {
        self.backup_with_progress(path, c, || Ok(()))
            .map_err(|e| c.check().err().unwrap_or(e))
    }
    /// Progress runs after each table/original is copied and before publication.
    pub fn backup_with_progress(
        &self,
        path: impl AsRef<Path>,
        c: &Control,
        mut progress: impl FnMut() -> Result<()>,
    ) -> Result<ArchiveOutcome> {
        self.backup_inner(path.as_ref(), c, &mut progress)
            .map_err(|e| c.check().err().unwrap_or(e))
    }
    fn backup_inner(
        &self,
        path: &Path,
        c: &Control,
        progress: &mut impl FnMut() -> Result<()>,
    ) -> Result<ArchiveOutcome> {
        c.check()?;
        let destination = destination(path)?;
        if destination.starts_with(storage::normalize_path(fs::canonicalize(&self.root)?)) {
            return Err(Error::new(
                "invalid_destination",
                "Backup must be outside the source library",
            ));
        }
        let conn = self.connect(true, c)?;
        let _life = self.lifecycle(c)?;
        let _writer = self.writer(c)?;
        let _recovery = locking::Lock::acquire(&self.root, "history-recovery.lock", true, c)?;
        let _interrupt = InterruptGuard::start(&conn, c)?;
        conn.execute_batch("BEGIN")?;
        let (library_id, schema_version, modified_sequence) = identity(&conn)?;
        super::recovery::check_public_versions(&conn)?;
        validate_telemetry(&conn, c)?;
        let stage = Stage::new(&destination)?;
        fs::create_dir(stage.0.join("tables"))?;
        fs::create_dir(stage.0.join("originals"))?;
        let mut manifest = Manifest {
            format_version: FORMAT,
            schema_version,
            public_versions: PUBLIC_VERSIONS,
            runtime: runtime(&conn)?,
            library_id,
            modified_sequence,
            tables: Vec::new(),
            originals: originals(&conn)?,
            history_recovery: Vec::new(),
        };
        for (schema, name) in tables(&conn)? {
            c.check()?;
            if !safe_name(&schema) || !safe_name(&name) {
                return Err(invalid(
                    "Table identifiers must not contain filesystem path syntax",
                ));
            }
            let rel = relation(&schema, &name);
            let path = format!("tables/{}.parquet", manifest.tables.len());
            let target = stage.0.join(&path);
            let cols = columns(&conn, &format!("SELECT * FROM {rel}"))?;
            let rows: i64 =
                conn.query_row(&format!("SELECT count(*) FROM {rel}"), [], |r| r.get(0))?;
            conn.execute_batch(&format!(
                "COPY {rel} TO {} (FORMAT PARQUET)",
                path_sql(&target)
            ))?;
            let read = format!("SELECT * FROM read_parquet({})", path_sql(&target));
            if columns(&conn, &read)? != cols {
                return Err(Error::new(
                    "incompatible_backup",
                    "Parquet cannot preserve this table's logical types",
                ));
            }
            let (bytes, sha256) = digest(&target, None, c)?;
            OpenOptions::new().write(true).open(&target)?.sync_all()?;
            progress()?;
            c.check()?;
            manifest.tables.push(Table {
                schema,
                name,
                columns: cols,
                rows,
                file: FileEntry {
                    path,
                    bytes,
                    sha256,
                },
            });
        }
        for entry in &manifest.originals {
            verify(
                &self.root,
                entry,
                "originals",
                Some(&stage.0.join(&entry.path)),
                c,
            )?;
            progress()?;
            c.check()?;
        }
        let recovery = self.root.join("history-recovery");
        if recovery.exists() {
            fs::create_dir(stage.0.join("history-recovery"))?;
            for entry in fs::read_dir(&recovery)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.ends_with(".json") {
                    continue;
                }
                if !safe_name(&name) {
                    return Err(invalid("Invalid history recovery filename"));
                }
                regular(&entry.path(), false)?;
                super::history::validate_recovery_input(&conn, &entry.path())?;
                let path = format!("history-recovery/{name}");
                let (bytes, sha256) = digest(&entry.path(), Some(&stage.0.join(&path)), c)?;
                manifest.history_recovery.push(FileEntry {
                    path,
                    bytes,
                    sha256,
                });
            }
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(stage.0.join("manifest.json"))?;
        serde_json::to_writer_pretty(&mut file, &manifest).map_err(invalid)?;
        if file.metadata()?.len() > MAX_MANIFEST_BYTES {
            return Err(invalid("Manifest exceeds 16 MiB"));
        }
        file.sync_all()?;
        drop(file);
        conn.execute_batch("COMMIT")?;
        progress()?;
        c.check()?;
        stage.publish(&destination, c)?;
        Ok(outcome("backed_up", destination, &manifest))
    }
    pub fn restore(
        backup: impl AsRef<Path>,
        path: impl AsRef<Path>,
        c: &Control,
    ) -> Result<ArchiveOutcome> {
        Self::restore_with_progress(backup, path, c, || Ok(()))
    }
}
impl Library {
    /// Progress runs after verified archive copies and before publication.
    pub fn restore_with_progress(
        backup: impl AsRef<Path>,
        path: impl AsRef<Path>,
        c: &Control,
        mut progress: impl FnMut() -> Result<()>,
    ) -> Result<ArchiveOutcome> {
        restore_inner(backup.as_ref(), path.as_ref(), c, &mut progress)
            .map_err(|e| c.check().err().unwrap_or(e))
    }
}
fn sync_tree(root: &Path, c: &Control) -> Result<()> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            c.check()?;
            let entry = entry?;
            let metadata = fs::symlink_metadata(entry.path())?;
            if linked(&metadata) {
                return Err(invalid("Unexpected link in staged library"));
            }
            if metadata.is_dir() {
                pending.push(entry.path());
            } else {
                OpenOptions::new()
                    .write(true)
                    .open(entry.path())?
                    .sync_all()?;
            }
        }
    }
    Ok(())
}
fn outcome(status: &str, path: PathBuf, m: &Manifest) -> ArchiveOutcome {
    ArchiveOutcome {
        status: status.into(),
        path,
        library_id: m.library_id.clone(),
        modified_sequence: m.modified_sequence,
        tables: m.tables.len(),
        originals: m.originals.len(),
    }
}
fn restore_inner(
    backup: &Path,
    path: &Path,
    c: &Control,
    progress: &mut impl FnMut() -> Result<()>,
) -> Result<ArchiveOutcome> {
    c.check()?;
    let destination = destination(path)?;
    regular(backup, true)?;
    regular(&backup.join("tables"), true)?;
    regular(&backup.join("originals"), true)?;
    regular(&backup.join("manifest.json"), false)?;
    let mut bytes = Vec::new();
    File::open(backup.join("manifest.json"))?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(invalid("Manifest exceeds 16 MiB"));
    }
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(invalid)?;
    let supported = manifest.format_version == FORMAT
        && manifest.schema_version == storage::SCHEMA_VERSION
        && manifest.public_versions == PUBLIC_VERSIONS;
    if !supported {
        return Err(Error::new(
            "incompatible_backup",
            "Unsupported archive or library schema version",
        ));
    }
    let stage = Stage::new(&destination)?;
    // First copy and verify into private staging. SQL never reads mutable archive input.
    fs::create_dir(stage.0.join("tables"))?;
    fs::create_dir(stage.0.join("originals"))?;
    let mut names = BTreeSet::new();
    let mut files = BTreeSet::new();
    for table in &manifest.tables {
        c.check()?;
        if !safe_name(&table.schema)
            || !safe_name(&table.name)
            || !names.insert((table.schema.clone(), table.name.clone()))
            || !files.insert(table.file.path.to_ascii_lowercase())
        {
            return Err(invalid("Invalid or duplicate table binding"));
        }
        verify(
            backup,
            &table.file,
            "tables",
            Some(&stage.0.join(&table.file.path)),
            c,
        )?;
    }
    for entry in &manifest.originals {
        if !files.insert(entry.path.to_ascii_lowercase()) {
            return Err(invalid("Duplicate original"));
        }
        verify(
            backup,
            entry,
            "originals",
            Some(&stage.0.join(&entry.path)),
            c,
        )?;
    }
    if !manifest.history_recovery.is_empty() {
        fs::create_dir(stage.0.join("history-recovery"))?;
        for entry in &manifest.history_recovery {
            if entry.bytes > 16 * 1024 * 1024 || !files.insert(entry.path.to_ascii_lowercase()) {
                return Err(invalid("Invalid history recovery input"));
            }
            verify(
                backup,
                entry,
                "history-recovery",
                Some(&stage.0.join(&entry.path)),
                c,
            )?;
        }
    }
    progress()?;
    c.check()?;
    let library = Library::open(&stage.0)?;
    library.initialize(c)?;
    {
        let conn = library.connect(false, c)?;
        let _interrupt = InterruptGuard::start(&conn, c)?;
        if runtime(&conn)? != manifest.runtime {
            return Err(Error::new(
                "incompatible_backup",
                "Archive runtime differs from the packaged runtime",
            ));
        }
        let required = tables(&conn)?;
        for (schema, name) in &required {
            let expected = columns(&conn, &format!("SELECT * FROM {}", relation(schema, name)))?;
            if !manifest
                .tables
                .iter()
                .any(|t| &t.schema == schema && &t.name == name && t.columns == expected)
            {
                return Err(invalid(
                    "Missing or incompatible required application table",
                ));
            }
        }
        conn.execute_batch("BEGIN")?;
        for name in [
            "contract",
            "identities",
            "columns",
            "signal_fields",
            "signal_declarations",
            "publications",
            "sessions",
            "sources",
        ] {
            conn.execute_batch(&format!("DROP VIEW discovery.{name}"))?;
        }
        for (schema, name) in required {
            conn.execute_batch(&format!("DROP TABLE {}", relation(&schema, &name)))?;
        }
        for table in &manifest.tables {
            c.check()?;
            let source = format!(
                "SELECT * FROM read_parquet({})",
                path_sql(&stage.0.join(&table.file.path))
            );
            if columns(&conn, &source)? != table.columns {
                return Err(invalid("Table column types do not match manifest"));
            }
            let rel = relation(&table.schema, &table.name);
            if table.schema == "telemetry" {
                conn.execute_batch(&format!("CREATE SCHEMA IF NOT EXISTS lake.telemetry; CREATE TABLE {rel} AS {source} LIMIT 0"))?;
                // The runtime cannot set options on transaction-local tables.
                // This catalog is private restore staging, so commit its empty
                // schema before starting the verified data publication.
                conn.execute_batch("COMMIT")?;
                conn.execute_batch(&format!("CALL lake.set_option('data_inlining_row_limit', 0, schema => 'telemetry', table_name => {}); BEGIN; INSERT INTO {rel} {source}",literal(&table.name)))?;
            } else {
                conn.execute_batch(&format!(
                    "CREATE SCHEMA IF NOT EXISTS lake.{}; CREATE TABLE {rel} AS {source}",
                    ident(&table.schema)
                ))?;
            }
            let count: i64 =
                conn.query_row(&format!("SELECT count(*) FROM {rel}"), [], |r| r.get(0))?;
            if count != table.rows {
                return Err(invalid("Table row count does not match manifest"));
            }
        }
        if identity(&conn)?
            != (
                manifest.library_id.clone(),
                manifest.schema_version,
                manifest.modified_sequence,
            )
            || originals(&conn)? != manifest.originals
        {
            return Err(invalid(
                "Library identity or referenced originals do not match manifest",
            ));
        }
        validate_telemetry(&conn, c)?;
        // Derived fingerprints and manifests are never proof of restored definitions.
        let bad: i64 = conn.query_row("SELECT count(*) FROM catalog.raw_publications WHERE contract_version IS DISTINCT FROM ? OR generator_version IS DISTINCT FROM ?", [publication::CONTRACT_VERSION, publication::GENERATOR_VERSION], |r| r.get(0))?;
        if bad != 0 {
            return Err(invalid("Unsupported archived publication version"));
        }
        conn.execute_batch("DROP TABLE catalog.raw_publications; DROP TABLE catalog.published_columns; DROP TABLE catalog.discovery_publication")?;
        super::publication::initialize_schema(&conn)?;
        super::publication::rebuild_discovery(&conn)?;
        super::recovery::reconstruct(&conn, c)?;
        c.check()?;
        conn.execute_batch("COMMIT")?;
    }
    super::recovery::validate(&library.connect(true, c)?, c)?;
    library.history_recover(c)?;
    // Relocate the trusted catalog generated here, after closing DuckLake.
    // Retired initializer tables can have absolute paths even when active tables
    // are relative. Keep both current and historical metadata self-contained.
    {
        let sqlite = rusqlite::Connection::open(stage.0.join("catalog.sqlite"))
            .map_err(|e| Error::new("sqlite", e))?;
        let old_root = format!(
            "{}/",
            library
                .root
                .join("data")
                .to_string_lossy()
                .replace('\\', "/")
        );
        let data_path = format!(
            "{}/",
            destination
                .join("data")
                .to_string_lossy()
                .replace('\\', "/")
        );
        sqlite
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| Error::new("sqlite", e))?;
        for table in [
            "ducklake_schema",
            "ducklake_table",
            "ducklake_data_file",
            "ducklake_delete_file",
        ] {
            let paths = sqlite.prepare(&format!("SELECT rowid,path FROM {table} WHERE path_is_relative IS NULL OR path_is_relative<>1"))
                .map_err(|e| Error::new("sqlite",e))?
                .query_map([], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))
                .map_err(|e| Error::new("sqlite",e))?
                .collect::<std::result::Result<Vec<_>,_>>()
                .map_err(|e| Error::new("sqlite",e))?;
            for (row, path) in paths {
                c.check()?;
                let suffix = path.strip_prefix(&old_root).ok_or_else(|| {
                    Error::new(
                        "incompatible_backup",
                        "Generated DuckLake path escapes the staged data root",
                    )
                })?;
                sqlite
                    .execute(
                        &format!("UPDATE {table} SET path=? WHERE rowid=?"),
                        rusqlite::params![format!("{data_path}{suffix}"), row],
                    )
                    .map_err(|e| Error::new("sqlite", e))?;
            }
        }
        let changed = sqlite
            .execute(
                "UPDATE ducklake_metadata SET value=? WHERE key='data_path'",
                [data_path],
            )
            .map_err(|e| Error::new("sqlite", e))?;
        if changed != 1 {
            return Err(invalid("Missing DuckLake data root"));
        }
        sqlite
            .execute_batch("COMMIT; PRAGMA wal_checkpoint(TRUNCATE)")
            .map_err(|e| Error::new("sqlite", e))?;
    }
    fs::remove_dir_all(stage.0.join("tables"))?;
    sync_tree(&stage.0, c)?;
    progress()?;
    c.check()?;
    stage.publish(&destination, c)?;
    Ok(outcome("restored", destination, &manifest))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manifest_requires_current_version_and_recovery_fields() {
        let current = serde_json::json!({
            "format_version": 6, "schema_version": storage::SCHEMA_VERSION, "public_versions": PUBLIC_VERSIONS,
            "runtime": "fixture", "library_id": "fixture", "modified_sequence": 0,
            "tables": [], "originals": [], "history_recovery": []
        });
        assert!(serde_json::from_value::<Manifest>(current.clone()).is_ok());
        for field in ["public_versions", "history_recovery"] {
            let mut missing = current.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<Manifest>(missing).is_err(),
                "{field} is required"
            );
            let mut null = current.clone();
            null[field] = serde_json::Value::Null;
            assert!(
                serde_json::from_value::<Manifest>(null).is_err(),
                "{field} cannot be null"
            );
        }
    }

    #[test]
    fn restore_rejects_missing_robot_telemetry_and_base_columns() {
        let root = tempfile::tempdir().unwrap();
        let c = Control::default();
        let library = Library::open(root.path().join("source")).unwrap();
        let robot = library.create_robot("Test", 2026, None, &c).unwrap();
        let archive = root.path().join("archive");
        library.backup(&archive, &c).unwrap();
        let manifest_path = archive.join("manifest.json");
        let original_manifest = fs::read(&manifest_path).unwrap();
        let target = root.path().join("restored");
        for missing in ["telemetry", "alignments"] {
            let mut manifest: Manifest = serde_json::from_slice(&original_manifest).unwrap();
            manifest.tables.retain(|t| {
                if missing == "telemetry" {
                    t.schema != "telemetry"
                } else {
                    !(t.schema == "catalog" && t.name == missing)
                }
            });
            fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
            assert_eq!(
                Library::restore(&archive, &target, &c).unwrap_err().code,
                "invalid_backup",
                "missing {missing}"
            );
            assert!(!target.exists());
        }

        library
            .connect(false, &c)
            .unwrap()
            .execute_batch(&format!(
                "ALTER TABLE telemetry.robot_{robot} DROP COLUMN source_time_us"
            ))
            .unwrap();
        let incomplete = root.path().join("incomplete-columns");
        assert_eq!(
            library.backup(&incomplete, &c).unwrap_err().code,
            "invalid_backup"
        );
        assert!(!incomplete.exists());
        assert!(!target.exists());
    }

    #[test]
    fn restore_rejects_old_archive_versions_without_publication() {
        let root = tempfile::tempdir().unwrap();
        let c = Control::default();
        let library = Library::open(root.path().join("source")).unwrap();
        library.create_robot("Robot", 2026, None, &c).unwrap();
        let archive = root.path().join("archive");
        library.backup(&archive, &c).unwrap();
        let path = archive.join("manifest.json");
        let original: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for (format, metadata) in [(4, 11), (5, 5), (5, 6), (5, 7), (5, 8), (5, 10)] {
            let mut manifest = original.clone();
            manifest["format_version"] = format.into();
            manifest["schema_version"] = metadata.into();
            fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
            let before = fs::read(&path).unwrap();
            let target = root.path().join("restored");
            assert_eq!(
                Library::restore(&archive, &target, &c).unwrap_err().code,
                "incompatible_backup"
            );
            assert!(!target.exists());
            assert_eq!(fs::read(&path).unwrap(), before);
        }
    }

    fn prepare_fixture_names(conn: &duckdb::Connection, robot: &str, c: &Control) {
        conn.execute_batch(&format!("INSERT INTO catalog.sessions VALUES ('session','{robot}','practice',NULL,NULL,NULL,'Payload',1); INSERT INTO catalog.recordings VALUES ('recording','session','source','unknown'); UPDATE catalog.sources SET recording_id='recording',original_path='fixture.wpilog',decoder='fixture',modified_sequence=1; UPDATE catalog.fields SET name='field',entry_id=1;")).unwrap();
        let signal =
            super::super::import::signal_registry::identity(robot, "wpilog", "", "", "field");
        conn.execute(
            "INSERT INTO catalog.recorded_signals VALUES (?,?,'wpilog','','','field')",
            duckdb::params![robot, signal],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO catalog.signal_columns SELECT ?,id,'DOUBLE' FROM catalog.fields",
            [signal],
        )
        .unwrap();
        conn.execute_batch("INSERT INTO catalog.source_provenance(source_id,format) SELECT id,'wpilog' FROM catalog.sources").unwrap();
        super::super::names::publish(conn, c).unwrap();
    }

    #[test]
    fn telemetry_validation_requires_catalog_field_columns() {
        let root = tempfile::tempdir().unwrap();
        let c = Control::default();
        let library = Library::open(root.path()).unwrap();
        let robot = library.create_robot("Test", 2026, None, &c).unwrap();
        let conn = library.connect(false, &c).unwrap();
        conn.execute(
            "INSERT INTO catalog.sources (id,robot_id) VALUES ('source',?)",
            [&robot],
        )
        .unwrap();
        conn.execute("INSERT INTO catalog.fields (id,robot_id,source_id,column_name,declared_type) VALUES ('0123456789abcdef0123456789abcdef',?,'source','f_0123456789abcdef0123456789abcdef','double')", [&robot]).unwrap();
        conn.execute(
            "INSERT INTO catalog.raw_columns VALUES ('0123456789abcdef0123456789abcdef',?,0)",
            [&robot],
        )
        .unwrap();
        prepare_fixture_names(&conn, &robot, &c);
        // Schema 2 keeps logical aliases in the catalog, with no physical field column.
        validate_telemetry(&conn, &c).unwrap();
        conn.execute_batch(&format!(
            "ALTER TABLE telemetry.robot_{robot} ADD COLUMN f_0123456789abcdef0123456789abcdef DOUBLE"
        ))
        .unwrap();
        assert_eq!(
            validate_telemetry(&conn, &c).unwrap_err().code,
            "invalid_backup"
        );
    }

    #[test]
    fn typed_payload_validation_rejects_bad_bindings_types_and_column_order() {
        let root = tempfile::tempdir().unwrap();
        let c = Control::default();
        let library = Library::open(root.path()).unwrap();
        let robot = library.create_robot("Payload", 2026, None, &c).unwrap();
        let conn = library.connect(false, &c).unwrap();
        let source = id();
        let field = id();
        let other_source = id();
        conn.execute(
            "INSERT INTO catalog.sources (id,robot_id) VALUES (?,?)",
            duckdb::params![source, robot],
        )
        .unwrap();
        conn.execute("INSERT INTO catalog.fields (id,robot_id,source_id,column_name,declared_type) VALUES (?,?,?,?,?)",duckdb::params![field,robot,source,format!("f_{field}"),"double"]).unwrap();
        conn.execute(
            "INSERT INTO catalog.sources (id,robot_id) VALUES (?,?)",
            duckdb::params![other_source, robot],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO catalog.raw_columns VALUES (?,?,0)",
            duckdb::params![field, robot],
        )
        .unwrap();
        prepare_fixture_names(&conn, &robot, &c);
        validate_telemetry(&conn, &c).unwrap();
        for (source_value, field_value, values) in [
            ("unknown".to_string(), field.clone(), "NULL,1"),
            (other_source.clone(), field.clone(), "NULL,1"),
            (source.clone(), "unknown".to_string(), "NULL,1"),
            (source.clone(), field.clone(), "NULL,NULL"),
            (source.clone(), field.clone(), "1,1"),
            (source.clone(), field.clone(), "1,NULL"),
        ] {
            conn.execute_batch(&format!("INSERT INTO telemetry.robot_{robot} (source_id,field_id,source_sequence,source_time_us,value_bigint,value_double) VALUES ({},{},0,1,{values})",literal(&source_value),literal(&field_value))).unwrap();
            assert_eq!(
                validate_telemetry(&conn, &c).unwrap_err().code,
                "invalid_backup"
            );
            conn.execute_batch(&format!("DELETE FROM telemetry.robot_{robot}"))
                .unwrap();
        }
        conn.execute_batch("UPDATE catalog.fields SET declared_type=NULL")
            .unwrap();
        assert!(validate_telemetry(&conn, &c).is_err());
        conn.execute_batch("UPDATE catalog.fields SET declared_type='double', id='invalid',column_name='f_invalid'").unwrap();
        assert!(validate_telemetry(&conn, &c).is_err());
        conn.execute(
            "UPDATE catalog.fields SET id=?,column_name=?",
            duckdb::params![field, format!("f_{field}")],
        )
        .unwrap();
        validate_telemetry(&conn, &c).unwrap();
        conn.execute_batch(&format!("CREATE TABLE telemetry.reordered AS SELECT field_id,source_id,* EXCLUDE(field_id,source_id) FROM telemetry.robot_{robot}; DROP TABLE telemetry.robot_{robot}; ALTER TABLE telemetry.reordered RENAME TO robot_{robot}")).unwrap();
        assert!(validate_telemetry(&conn, &c).is_err());
    }
    #[test]
    fn parquet_types_and_relocation() {
        let root = tempfile::tempdir().unwrap();
        let c = Control::default();
        let l = Library::open(root.path().join("source")).unwrap();
        l.initialize(&c).unwrap();
        {
            let conn = l.connect(false, &c).unwrap();
            conn.execute_batch("CREATE SCHEMA future; CREATE TABLE future.\"extra table\" AS SELECT true b, 123::BIGINT i, 1.25::DOUBLE d, 'str'::VARCHAR s, from_hex('00ff') blob, [1::BIGINT,NULL] arr, 1.5::FLOAT f, NULL::VARCHAR n, [true,false] flags").unwrap();
        }
        let expected = l
            .query(
                "SELECT * FROM future.\"extra table\"",
                query::Limits::default(),
                &c,
            )
            .unwrap();
        let backup = root.path().join("backup");
        l.backup(&backup, &c).unwrap();
        let restored = root.path().join("restored");
        Library::restore(&backup, &restored, &c).unwrap();
        {
            let sqlite = rusqlite::Connection::open(restored.join("catalog.sqlite")).unwrap();
            for table in [
                "ducklake_schema",
                "ducklake_table",
                "ducklake_data_file",
                "ducklake_delete_file",
            ] {
                let stale: i64 = sqlite
                    .query_row(
                        &format!("SELECT count(*) FROM {table} WHERE path LIKE '%.hawk-archive-%'"),
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(stale, 0, "{table} retains a staging path");
            }
        }
        fs::remove_dir_all(&l.root).unwrap();
        fs::remove_dir_all(backup).unwrap();
        let actual = Library::open(&restored)
            .unwrap()
            .query(
                "SELECT * FROM future.\"extra table\"",
                query::Limits::default(),
                &c,
            )
            .unwrap();
        assert_eq!(actual.rows, expected.rows);
    }
}
