use super::*;

#[derive(Debug, Clone, Serialize)]
pub struct RegenerationOutcome {
    pub status: String,
    pub source_id: String,
    pub revision: i64,
    pub publication_token: String,
    pub observations: i64,
}

#[derive(Debug, PartialEq)]
struct Source {
    robot: String,
    digest: String,
    length: i64,
    retained: String,
    decoder: String,
    format: i64,
    revision: i64,
    token: String,
}
fn source_state(conn: &duckdb::Connection, source: &str) -> Result<Source> {
    conn.query_row("SELECT robot_id,sha256,byte_length,retained_path,decoder,format_version,revision,publication_token FROM catalog.sources JOIN catalog.files USING(sha256) WHERE id=?", [source], |r| Ok(Source {
        robot:r.get(0)?,digest:r.get(1)?,length:r.get(2)?,retained:r.get(3)?,decoder:r.get(4)?,format:r.get(5)?,revision:r.get(6)?,token:r.get(7)?
    })).map_err(|e| match e {
        duckdb::Error::QueryReturnedNoRows => Error::new("missing_entity", "Source does not exist"),
        e => e.into(),
    })
}
fn compatible(conn: &duckdb::Connection, state: &Source) -> Result<bool> {
    let schema: i64 = conn.query_row("SELECT schema_version FROM catalog.library", [], |r| {
        r.get(0)
    })?;
    let hoot = state.decoder == HOOT_DECODER;
    if schema != super::storage::SCHEMA_VERSION
        || !(hoot && state.format == 19 || state.decoder == DECODER && state.format == 256)
    {
        return Err(Error::new(
            "incompatible_source",
            "Regeneration requires the current library format and decoder with WPILog 1.0 or Hoot compliancy 19",
        ));
    }
    if state.robot.len() != 32 || !state.robot.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::new(
            "incompatible_source",
            "Invalid physical robot binding",
        ));
    }
    Ok(hoot)
}
fn bind_fields(
    conn: &duckdb::Connection,
    source: &str,
    robot: &str,
    fields: &mut [Field],
    hoot: PreparedHoot<'_, '_>,
) -> Result<()> {
    let mut statement = conn.prepare("SELECT f.id,f.robot_id,f.entry_id,f.lifecycle,f.name,f.declared_type,c.signal_id,f.metadata,c.sql_type FROM catalog.fields f JOIN catalog.signal_columns c ON f.column_name='f_' || c.field_id WHERE f.source_id=? ORDER BY f.lifecycle")?;
    let rows = statement
        .query_map([source], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let invalid = || {
        Error::new(
            "incompatible_source",
            "Decoded fields do not match durable physical field bindings",
        )
    };
    if rows.len() != fields.len() {
        return Err(invalid());
    }
    for (row, field) in rows.into_iter().zip(fields) {
        let recorded = hoot.and_then(|(_, report)| report.schema.get(field.entry));
        let expected = signal_registry::identity(
            robot,
            if hoot.is_some() { "hoot" } else { "wpilog" },
            recorded.map_or("", |s| s.bus.as_str()),
            recorded.and_then(|s| s.device.as_deref()).unwrap_or(""),
            &field.name,
        );
        if row.0.len() != 32
            || !row.0.bytes().all(|b| b.is_ascii_hexdigit())
            || row.1 != robot
            || row.2 != i64::from(field.entry)
            || row.3 != field.lifecycle
            || row.4 != field.name
            || row.5 != field.declared
            || row.6 != expected
            || row.8 != field.sql_type
            || row.7 != field.metadata
        {
            return Err(invalid());
        }
        field.id = row.0;
    }
    Ok(())
}
impl Library {
    /// Replace only derived rows using the retained original and current compatible decoder.
    pub fn regenerate(&self, source: &str, c: &Control) -> Result<RegenerationOutcome> {
        self.regenerate_with_progress(source, c, |_| Ok(()))
    }
    /// Prepared runs before the writer lock; Writing and BeforeCommit run inside it.
    pub fn regenerate_with_progress(
        &self,
        source: &str,
        c: &Control,
        progress: impl FnMut(ImportPhase) -> Result<()>,
    ) -> Result<RegenerationOutcome> {
        self.regenerate_controlled(source, c, progress)
            .map_err(|error| {
                if error.code == "indeterminate" {
                    error
                } else {
                    c.check().err().unwrap_or(error)
                }
            })
    }
    fn regenerate_controlled(
        &self,
        source: &str,
        c: &Control,
        mut progress: impl FnMut(ImportPhase) -> Result<()>,
    ) -> Result<RegenerationOutcome> {
        let conn = self.connect(false, c)?;
        let _life = self.lifecycle(c)?;
        let interrupt = InterruptGuard::start(&conn, c)?;
        let state = source_state(&conn, source)?;
        let hoot = compatible(&conn, &state)?;
        // Accept exactly a managed direct child, rejecting symlinks/reparse points.
        let relative = Path::new(&state.retained);
        let parts: Vec<_> = relative.components().collect();
        if parts.len() != 2
            || parts[0] != std::path::Component::Normal("originals".as_ref())
            || !matches!(parts[1], std::path::Component::Normal(_))
        {
            return Err(Error::new(
                "invalid_retained_original",
                "Unsafe retained path",
            ));
        }
        let path = self.root.join(relative);
        for path in [self.root.join("originals"), path.clone()] {
            let metadata = std::fs::symlink_metadata(path)?;
            #[cfg(windows)]
            let linked = {
                use std::os::windows::fs::MetadataExt;
                metadata.file_attributes() & 0x400 != 0
            };
            #[cfg(not(windows))]
            let linked = metadata.file_type().is_symlink();
            if linked {
                return Err(Error::new(
                    "invalid_retained_original",
                    "Retained paths cannot contain links",
                ));
            }
        }
        require_regular_file(&path)?;
        let mut file = File::open(&path)?;
        let mut bytes = Vec::new();
        let mut hash = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            c.check()?;
            progress(ImportPhase::Reading)?;
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            if state.length < 0 || (bytes.len() as u128 + n as u128) > state.length as u128 {
                return Err(Error::new(
                    "invalid_retained_original",
                    "Retained original exceeds its recorded length",
                ));
            }
            hash.update(&buffer[..n]);
            bytes.extend_from_slice(&buffer[..n]);
        }
        if bytes.len() as i64 != state.length || format!("{:x}", hash.finalize()) != state.digest {
            return Err(Error::new(
                "invalid_retained_original",
                "Retained original length or SHA-256 does not match",
            ));
        }
        if !hoot && i64::from(DataLogReader::new(&bytes).get_version()) != state.format {
            return Err(Error::new(
                "incompatible_source",
                "Retained format differs from catalog",
            ));
        }
        let hoot_reader = if hoot {
            Some(hoot_polars::HootReader::with_options(
                &bytes,
                hoot_polars::DecodeOptions {
                    tail_policy: hoot_polars::TailPolicy::Lenient,
                    ..Default::default()
                },
            )?)
        } else {
            None
        };
        let hoot_report = hoot_reader
            .as_ref()
            .map(|reader| reader.infer_schema())
            .transpose()?;
        let prepared_hoot = hoot_reader.as_ref().zip(hoot_report.as_ref());
        let (mut fields, observations, _) =
            prepare_fields(source, &bytes, prepared_hoot, c, &mut progress)?;
        bind_fields(&conn, source, &state.robot, &mut fields, prepared_hoot)?;
        let bindings: Vec<_> = fields.iter().map(|field| field.id.clone()).collect();
        progress(ImportPhase::Prepared)?;
        let _writer = self.writer(c)?;
        if source_state(&conn, source)? != state {
            return Err(Error::new(
                "conflict",
                "Source changed while regeneration was preparing",
            ));
        }
        compatible(&conn, &state)?;
        bind_fields(&conn, source, &state.robot, &mut fields, prepared_hoot)?;
        if fields.iter().map(|field| &field.id).ne(bindings.iter()) {
            return Err(Error::new(
                "conflict",
                "Field bindings changed during preparation",
            ));
        }
        let revision = state
            .revision
            .checked_add(1)
            .ok_or_else(|| Error::new("incompatible_source", "Source revision overflow"))?;
        let token = id();
        conn.execute_batch("BEGIN")?;
        let result = (|| -> Result<()> {
            c.check()?;
            progress(ImportPhase::Writing)?;
            conn.execute(
                &format!(
                    "DELETE FROM telemetry.robot_{} WHERE source_id=?",
                    state.robot
                ),
                [source],
            )?;
            conn.execute("DELETE FROM catalog.controls WHERE source_id=?", [source])?;
            write_telemetry(
                &conn,
                &state.robot,
                source,
                &bytes,
                prepared_hoot,
                &fields,
                observations as u64,
                c,
                &mut progress,
            )?;
            conn.execute_batch("UPDATE catalog.library SET modified_sequence=modified_sequence+1")?;
            conn.execute("UPDATE catalog.sources SET revision=?,publication_token=?,observations=?,modified_sequence=(SELECT modified_sequence FROM catalog.library) WHERE id=?",params![revision,token,observations,source])?;
            super::super::publication::validate_recorded(&conn, &state.robot, c)?;

            progress(ImportPhase::BeforeCommit)?;
            c.check()?;
            Ok(())
        })();
        if let Err(error) = result {
            rollback_regeneration(&conn, interrupt);
            return Err(error);
        }
        let commit = conn.execute_batch("COMMIT");
        drop(interrupt);
        drop(conn);
        if let Err(error) = commit {
            self.reconcile_regeneration(source, revision, &token, &error.into())?;
        }
        Ok(RegenerationOutcome {
            status: "regenerated".into(),
            source_id: source.into(),
            revision,
            publication_token: token,
            observations,
        })
    }
    fn reconcile_regeneration(
        &self,
        source: &str,
        revision: i64,
        token: &str,
        cause: &Error,
    ) -> Result<()> {
        // A cancelled caller must not interrupt determination of the durable outcome.
        match self.connect(true, &Control::default()).and_then(|conn| {
            conn.execute_batch("BEGIN")?;
            let _interrupt = InterruptGuard::start(&conn, &Control::default())?;
            let state = source_state(&conn, source)?;
            super::super::publication::validate_robot(&conn, &state.robot, &Control::default())?;
            Ok(state)
        }) {
            Ok(state) if state.revision == revision && state.token == token => Ok(()),
            Ok(_) => Err(Error::new("publication_failed", cause)),
            Err(_) => Err(Error::new(
                "indeterminate",
                format!("Cannot reconcile regeneration token {token} for source {source}: {cause}"),
            )),
        }
    }
}

// Stop the watchdog before rollback so cancellation cannot interrupt cleanup.
fn rollback_regeneration(conn: &duckdb::Connection, interrupt: InterruptGuard) {
    drop(interrupt);
    let _ = conn.execute_batch("ROLLBACK");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_sql_rolls_back_rows_and_publication_before_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let robot = library
            .create_robot("Cancel", 2026, None, &Control::default())
            .unwrap();
        let input = dir.path().join("input.wpilog");
        super::super::test_fixture::fixture(&input, false);
        let source = library
            .import(&input, &robot, &Control::default())
            .unwrap()
            .source_id;
        let original = source_state(
            &library.connect(true, &Control::default()).unwrap(),
            &source,
        )
        .unwrap();
        for timeout in [false, true] {
            let conn = library.connect(false, &Control::default()).unwrap();
            conn.execute_batch("BEGIN").unwrap();
            conn.execute("UPDATE catalog.sources SET revision=revision+1,publication_token='uncommitted' WHERE id=?", [&source]).unwrap();
            let control = if timeout {
                Control::new(Duration::from_millis(50))
            } else {
                Control::default()
            };
            let interrupt = InterruptGuard::start(&conn, &control).unwrap();
            let cancel = control.clone();
            let worker = (!timeout).then(|| {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(50));
                    cancel.cancel();
                })
            });
            // A long SQL expression on six stored rows exercises interruption inside
            // DuckDB without a large fixture or waiting for a production-size DELETE.
            let result = conn.execute(&format!("DELETE FROM telemetry.robot_{robot} WHERE source_id=? AND (SELECT sum(i::HUGEINT) FROM range(1000000000000) t(i)) >= 0"), [&source]);
            if let Some(worker) = worker {
                worker.join().unwrap();
            }
            assert!(result.is_err());
            assert_eq!(
                control.check().unwrap_err().code,
                if timeout { "timeout" } else { "cancelled" }
            );
            rollback_regeneration(&conn, interrupt);
            drop(conn);
            let conn = library.connect(true, &Control::default()).unwrap();
            assert_eq!(source_state(&conn, &source).unwrap(), original);
            let count: i64 = conn
                .query_row(
                    &format!("SELECT count(*) FROM telemetry.robot_{robot}"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 6);
        }
    }
    #[test]
    fn restores_missing_rows_rejects_incompatible_state_and_reconciles_exact_token() {
        let dir = tempfile::tempdir().unwrap();
        let l = Library::open(dir.path()).unwrap();
        let c = Control::default();
        let robot = l.create_robot("Test", 2026, None, &c).unwrap();
        let input = dir.path().join("a.wpilog");
        super::super::test_fixture::fixture(&input, false);
        let source = l.import(&input, &robot, &c).unwrap().source_id;
        let cause = Error::new("database", "lost acknowledgement");
        let initial = source_state(&l.connect(true, &c).unwrap(), &source).unwrap();
        assert_eq!(
            l.reconcile_regeneration(&source, initial.revision + 1, &id(), &cause)
                .unwrap_err()
                .code,
            "publication_failed"
        );
        {
            let conn = l.connect(false, &c).unwrap();
            conn.execute(
                &format!("DELETE FROM telemetry.robot_{robot} WHERE source_id=?"),
                [&source],
            )
            .unwrap();
            conn.execute("DELETE FROM catalog.controls WHERE source_id=?", [&source])
                .unwrap();
        }
        let result = l.regenerate(&source, &c).unwrap();
        assert_eq!(result.observations, 6);
        l.reconcile_regeneration(&source, result.revision, &result.publication_token, &cause)
            .unwrap();
        {
            let conn = l.connect(false, &c).unwrap();
            conn.execute_batch("UPDATE catalog.raw_publications SET generator_version=999")
                .unwrap();
            assert_eq!(
                l.reconcile_regeneration(
                    &source,
                    result.revision,
                    &result.publication_token,
                    &cause
                )
                .unwrap_err()
                .code,
                "indeterminate"
            );
            conn.execute_batch(&format!(
                "UPDATE catalog.raw_publications SET generator_version={}",
                super::publication::GENERATOR_VERSION
            ))
            .unwrap();
        }
        assert_eq!(
            l.reconcile_regeneration(&source, result.revision, &initial.token, &cause)
                .unwrap_err()
                .code,
            "publication_failed"
        );
        for (change, restore) in [
            (
                "UPDATE catalog.library SET schema_version=99".to_string(),
                format!(
                    "UPDATE catalog.library SET schema_version={}",
                    super::storage::SCHEMA_VERSION
                ),
            ),
            (
                "UPDATE catalog.sources SET decoder='unsupported'".to_string(),
                format!("UPDATE catalog.sources SET decoder='{}'", DECODER),
            ),
            (
                "UPDATE catalog.sources SET format_version=99".to_string(),
                "UPDATE catalog.sources SET format_version=256".to_string(),
            ),
            (
                "UPDATE catalog.files SET retained_path='../a.wpilog'".to_string(),
                format!("UPDATE catalog.files SET retained_path='originals/{source}.wpilog'"),
            ),
            (
                "UPDATE catalog.fields SET column_name='invalid'".to_string(),
                "UPDATE catalog.fields SET column_name='f_' || id".to_string(),
            ),
        ] {
            // Keep the fixture connection: incompatible versions now refuse new writable attachments.
            let fixture = l.connect(false, &c).unwrap();
            fixture.execute_batch(&change).unwrap();
            assert!(l.regenerate(&source, &c).is_err(), "{change}");
            fixture.execute_batch(&restore).unwrap();
            drop(fixture);
            let state = source_state(&l.connect(true, &c).unwrap(), &source).unwrap();
            assert_eq!(state.revision, result.revision);
            assert_eq!(state.token, result.publication_token);
        }
        let count: i64 = l
            .connect(true, &c)
            .unwrap()
            .query_row(
                &format!("SELECT count(*) FROM telemetry.robot_{robot}"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 6);
        let unavailable = tempfile::tempdir().unwrap();
        let broken = Library::open(unavailable.path()).unwrap();
        std::fs::write(unavailable.path().join("catalog.sqlite"), b"broken").unwrap();
        assert_eq!(
            broken
                .reconcile_regeneration(&source, result.revision, &result.publication_token, &cause)
                .unwrap_err()
                .code,
            "indeterminate"
        );
    }
}
