//! Derive placements in the import transaction. Pairwise diagnostics are read-only.
use super::clocks::{Clock, estimate, load_evidence};
use super::correlation::{correlate, event_offset, numeric_samples};
use super::*;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlignmentRequest {
    pub sha256: String,
    pub reference_sha256: String,
    pub proposal: Option<AlignmentProposal>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum AlignmentProposal {
    ManualEvent {
        target_time_us: i64,
        reference_time_us: i64,
    },
    Correlation {
        name: String,
        declared_type: String,
        min_offset_us: i64,
        max_offset_us: i64,
        step_us: i64,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AlignmentPreview {
    pub sha256: String,
    pub reference_sha256: String,
    pub revision: i64,
    pub offset_us: Option<i64>,
    pub reference_offset_us: i64,
    pub method: Option<String>,
    pub residual_us: Option<i64>,
    pub warning: String,
    pub proposal: Option<AlignmentProposal>,
    pub similarity: Option<String>,
    pub overlap: Option<usize>,
}

/// Verify a proposed assignment before publishing it. Multiple matching
/// sessions (e.g. replays) require a human choice.
pub(super) fn verified_session(
    conn: &Connection,
    source: &str,
    candidates: &HashMap<String, String>,
) -> Result<Option<String>> {
    let c = Control::new(Duration::from_secs(20));
    let _interrupt = InterruptGuard::start(conn, &c)?;
    let ids = candidates
        .keys()
        .map(|id| literal(id))
        .collect::<Vec<_>>()
        .join(",");
    let mut sources = conn.prepare(&format!(
        "SELECT source_id, start_us, end_us, start_epoch_us
         FROM source_files LEFT JOIN hoot_headers USING(source_id)
         WHERE source_id=? OR source_id IN ({ids}) ORDER BY source_id"
    ))?;
    let mut rows = sources.query([source])?;
    let mut clocks = Vec::new();
    let mut headers = Vec::new();
    while let Some(row) = rows.next()? {
        clocks.push(Clock::new(row.get(0)?, row.get(1)?, row.get(2)?));
        headers.push(row.get::<_, Option<i64>>(3)?);
    }
    load_evidence(conn, &mut clocks, &c)?;
    let incoming = clocks
        .iter()
        .position(|clock| clock.source == source)
        .ok_or_else(|| Error::new("invalid_catalog", "The uploaded log is missing."))?;
    let mut selected = None;
    for (i, clock) in clocks.iter().enumerate() {
        if i == incoming
            || !clocks[incoming].same_capture(clock, headers[incoming], headers[i], &c)?
        {
            continue;
        }
        let session = &candidates[&clock.source];
        if selected.is_some_and(|prev| prev != session) {
            return Ok(None);
        }
        selected = Some(session);
    }
    Ok(selected.cloned())
}

/// Choose the same reference on a laptop, the team server and a rebuilt
/// backup, even if the Hoot arrived before the WPILog. Never assign a base
/// time to a lone recording or an unsupported pair.
// Existing libraries lack evidence for the offsets computed before this feature.
pub(super) fn backfill(conn: &Connection) -> Result<()> {
    let pending = conn.prepare(
        "SELECT min(source_id) FROM alignments WHERE method IS NULL AND warning IS NULL GROUP BY session_id"
    )?.query_map([], |row| row.get::<_, String>(0))?.collect::<duckdb::Result<Vec<_>>>()?;
    if !pending.is_empty() {
        for source in pending {
            recompute(conn, &source)?;
        }
        conn.execute_batch("UPDATE server_state SET revision=revision+1")?;
    }
    Ok(())
}

pub(super) fn recompute(conn: &Connection, source: &str) -> Result<()> {
    let session: String = conn.query_row(
        "SELECT session_id FROM alignments WHERE source_id=?",
        [source],
        |r| r.get(0),
    )?;
    let mut clocks = Vec::new();
    let mut wpilog = Vec::new();
    let mut sources = conn.prepare(
        "SELECT source_id, start_us, end_us, format='wpilog'
         FROM source_files JOIN alignments USING(source_id) WHERE session_id=? ORDER BY source_id",
    )?;
    let mut rows = sources.query([&session])?;
    while let Some(row) = rows.next()? {
        clocks.push(Clock::new(row.get(0)?, row.get(1)?, row.get(2)?));
        wpilog.push(row.get::<_, bool>(3)?);
    }
    if clocks.len() < 2 {
        conn.execute(
            "UPDATE alignments SET reference_source_id=NULL, offset_us=NULL, method=NULL,
            residual_us=NULL, warning='Single recording' WHERE source_id=?",
            [source],
        )?;
        return Ok(());
    }
    let c = Control::new(Duration::from_secs(20));
    let _interrupt = InterruptGuard::start(conn, &c)?;
    load_evidence(conn, &mut clocks, &c)?;
    // A log can have plausible edges but no match. Try the next reference
    // before concluding that none of the other recordings can be aligned.
    let mut candidates: Vec<_> = clocks
        .iter()
        .enumerate()
        .filter(|(_, clock)| clock.has_evidence())
        .collect();
    candidates.sort_by_key(|(i, _)| !wpilog[*i]);
    let mut chosen = None;
    for (_, reference) in candidates {
        let estimates = clocks
            .iter()
            .map(|clock| estimate(clock, Some(reference), 0, &c))
            .collect::<Result<Vec<_>>>()?;
        if estimates.iter().filter(|e| e.offset.is_some()).count() >= 2 {
            chosen = Some((reference, estimates));
            break;
        }
    }
    let mut update = conn.prepare(
        "UPDATE alignments SET offset_us=?, reference_source_id=?,
        method=?, residual_us=?, warning=? WHERE source_id=?",
    )?;
    for (i, clock) in clocks.iter().enumerate() {
        if let Some((reference, estimates)) = &chosen {
            let e = &estimates[i];
            update.execute(params![
                e.offset,
                reference.source,
                e.method,
                e.residual,
                (!e.warning.is_empty()).then_some(e.warning),
                clock.source
            ])?;
        } else {
            let warning = if clock.conflict {
                "Conflicting clock anchors"
            } else {
                "No matching clock evidence"
            };
            update.execute(params![
                None::<i64>,
                None::<String>,
                None::<String>,
                None::<i64>,
                warning,
                clock.source
            ])?;
        }
    }
    c.check()
}

impl Store {
    pub fn align(&mut self, request: AlignmentRequest) -> Result<AlignmentPreview> {
        let c = Control::new(Duration::from_secs(20));
        let _interrupt = InterruptGuard::start(&self.conn, &c)?;
        let tx = self.conn.transaction()?;
        let (target, reference, reference_offset, revision, bounds) = tx
            .query_row(
                "SELECT t.source_id, t.start_us, t.end_us, r.source_id, r.start_us, r.end_us,
                        r.offset_us, revision
                 FROM sources t JOIN sources r USING (session_id) CROSS JOIN server_state
                 WHERE t.sha256=? AND r.sha256=? AND t.source_id<>r.source_id",
                params![request.sha256, request.reference_sha256],
                |row| {
                    Ok((
                        Clock::new(row.get(0)?, row.get(1)?, row.get(2)?),
                        Clock::new(row.get(3)?, row.get(4)?, row.get(5)?),
                        row.get::<_, Option<i64>>(6)?,
                        row.get(7)?,
                        [row.get::<_, i64>(1)?, row.get::<_, i64>(2)?],
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| {
                Error::new(
                    "invalid_alignment",
                    "Choose two different logs from the same session.",
                )
            })?;
        let reference_offset_us = reference_offset.unwrap_or(0);
        let mut preview = AlignmentPreview {
            sha256: request.sha256,
            reference_sha256: request.reference_sha256,
            revision,
            offset_us: None,
            reference_offset_us,
            method: None,
            residual_us: None,
            warning: String::new(),
            proposal: request.proposal,
            similarity: None,
            overlap: None,
        };
        let target_id = target.source.clone();
        let reference_id = reference.source.clone();
        match &preview.proposal {
            None => {
                let mut clocks = [target, reference];
                let reversed = clocks[0].source > clocks[1].source;
                if reversed {
                    clocks.reverse();
                }
                load_evidence(&tx, &mut clocks, &c)?;
                if reversed {
                    clocks.reverse();
                }
                let [target, reference] = clocks;
                let result = estimate(&target, Some(&reference), reference_offset_us, &c)?;
                preview.offset_us = result.offset;
                preview.method = result.method.map(str::to_owned);
                preview.residual_us = result.residual;
                preview.warning = result.warning.into();
            }
            Some(AlignmentProposal::ManualEvent {
                target_time_us,
                reference_time_us,
            }) => {
                let mut observed = tx.prepare("SELECT EXISTS(SELECT 1 FROM telemetry.all_samples WHERE source_id=? AND source_time_us=?)")?;
                for (source, time) in [
                    (&target_id, target_time_us),
                    (&reference_id, reference_time_us),
                ] {
                    if !observed.query_row(params![source, time], |r| r.get::<_, bool>(0))? {
                        return Err(Error::new(
                            "invalid_alignment",
                            "Choose an observed source timestamp from each log.",
                        ));
                    }
                }
                preview.offset_us = Some(event_offset(
                    *reference_time_us,
                    reference_offset_us,
                    *target_time_us,
                )?);
                preview.method = Some("manual_event".into());
            }
            Some(AlignmentProposal::Correlation {
                name,
                declared_type,
                min_offset_us,
                max_offset_us,
                step_us,
            }) => {
                let column = match declared_type.as_str() {
                    "int64" => "value_bigint",
                    "float" => "value_float",
                    "double" => "value_double",
                    _ => {
                        return Err(Error::new(
                            "invalid_alignment",
                            "Choose a numeric field found in both logs.",
                        ));
                    }
                };
                let mut samples = tx.prepare(&format!(
                    "SELECT source_time_us,CAST({column} AS DOUBLE),CAST({column} AS VARCHAR)
                     FROM telemetry.all_samples JOIN fields USING(source_id,field_id)
                     WHERE source_id=? AND name=? AND declared_type=?
                     ORDER BY source_time_us,source_sequence LIMIT 4097"
                ))?;
                let mut load = |source: &str| {
                    numeric_samples(samples.query(params![source, name, declared_type])?, &c)
                };
                let (score, offset, count) = correlate(
                    &load(&target_id)?,
                    &load(&reference_id)?,
                    declared_type,
                    [*min_offset_us, *max_offset_us, *step_us],
                    reference_offset_us,
                    &c,
                )?;
                preview.offset_us = Some(offset);
                preview.method = Some("correlation".into());
                preview.similarity = Some(score.to_string());
                preview.overlap = Some(count);
                preview.warning = "Similarity does not measure timing uncertainty.".into();
            }
        }
        if preview
            .offset_us
            .is_some_and(|offset| bounds.iter().any(|t| t.checked_add(offset).is_none()))
        {
            return Err(Error::new(
                "invalid_alignment",
                "The clock offset moves timestamps out of range.",
            ));
        }
        c.check()?;
        Ok(preview)
    }
}

#[cfg(test)]
#[path = "../../../tests/common/alignment_fixture.rs"]
mod fixture;
#[cfg(test)]
#[path = "../../../tests/common/interpretation_fixture.rs"]
mod interpretation_fixture;

#[cfg(test)]
mod tests {
    use super::*;

    fn upload(db: &mut Store, path: &Path, session: &str) -> String {
        let bytes = std::fs::read(path).unwrap();
        db.upload(
            Upload {
                robot: "Clock".into(),
                team: None,
                season: None,
                session: session.into(),
                filename: path.file_name().unwrap().to_str().unwrap().to_owned(),
            },
            &bytes,
        )
        .unwrap()
        .sha256
    }

    fn offset(db: &Store, hash: &str) -> Option<i64> {
        db.conn
            .query_row(
                "SELECT offset_us FROM sources WHERE sha256=?",
                [hash],
                |r| r.get(0),
            )
            .unwrap()
    }

    #[test]
    fn automatic_pairing_checks_aliases_replays_and_ambiguous_sessions() {
        let root = tempfile::tempdir().unwrap();
        let mut db = Store::open(root.path()).unwrap();
        let record = |db: &mut Store, filename: &str, start: u64, session: &str| {
            let path = root.path().join(filename);
            fixture::transitions(&path, &[start, start + 10, start + 25, start + 50]);
            let hash = upload(db, &path, session);
            catalog::read(&db.conn, &file_id(&hash)).unwrap().session
        };
        let first = record(&mut db, "txfor_Q5_2026-03-21.wpilog", 0, "");
        assert_eq!(first, "TXFOR Q5");
        assert_eq!(record(&mut db, "2026txfor_QM05.wpilog", 100, ""), first);
        assert_ne!(record(&mut db, "2025txfor_Q5.wpilog", 200, ""), first);
        assert_ne!(record(&mut db, "txfor_E5.wpilog", 300, ""), first);
        let path = root.path().join("txfor_Q5_replay.wpilog");
        fixture::transitions(&path, &[0, 10, 30, 60]);
        let replay = upload(&mut db, &path, "");
        assert_eq!(
            catalog::read(&db.conn, &file_id(&replay)).unwrap().session,
            "TXFOR Q5 (2)"
        );
        assert_eq!(offset(&db, &replay), None);
        assert_eq!(record(&mut db, "txfor_Q5.wpilog", 400, "Second"), "Second");
        let ambiguous = record(&mut db, "txfor_Q5.wpilog", 500, "");
        assert_eq!(ambiguous, "TXFOR Q5 (3)");
    }

    #[test]
    fn header_times_verify_both_upload_orders_without_claiming_sample_alignment() {
        for hoot_first in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let mut db = Store::open(root.path()).unwrap();
            let wpilog = root.path().join("akit_txfor_Q1.wpilog");
            let hoot = root.path().join("TXFOR_Q1_rio.hoot");
            let seconds = 1_774_000_000_i64;
            let epoch = seconds * 1_000_000;
            interpretation_fixture::write(
                &wpilog,
                &[
                    ("/SystemStats/SystemTimeValid", "boolean"),
                    ("/SystemStats/EpochTimeMicros", "int64"),
                ],
                &[
                    (1, 0, vec![1]),
                    (2, 1, (epoch + 1).to_le_bytes().to_vec()),
                    (2, 2_000_000, (epoch + 2_000_000).to_le_bytes().to_vec()),
                ],
            );
            let mut bytes =
                include_bytes!("../../../tests/fixtures/synthetic-two-double.hoot").to_vec();
            bytes[..64].fill(0);
            bytes[..8].copy_from_slice(b"canivore");
            bytes[72..80].copy_from_slice(&seconds.to_le_bytes());
            std::fs::write(&hoot, &bytes).unwrap();
            let order = if hoot_first {
                [&hoot, &wpilog]
            } else {
                [&wpilog, &hoot]
            };
            for path in order {
                let hash = upload(&mut db, path, "");
                assert_eq!(
                    catalog::read(&db.conn, &file_id(&hash)).unwrap().session,
                    "TXFOR Q1"
                );
                assert_eq!(offset(&db, &hash), None);
            }
            // Simulate opening an existing database that hasn't indexed its headers.
            db.conn.execute_batch("DELETE FROM hoot_headers").unwrap();
            drop(db);
            let mut db = Store::open(root.path()).unwrap();
            let labels = db
                .reader()
                .unwrap()
                .query("SELECT DISTINCT source_label FROM records ORDER BY source_label")
                .unwrap();
            assert_eq!(
                serde_json::json!(labels.rows),
                serde_json::json!([["canivore"], ["wpilog"]])
            );
            for (i, time) in [seconds + 3600, 0].into_iter().enumerate() {
                bytes[72..80].copy_from_slice(&time.to_le_bytes());
                std::fs::write(&hoot, &bytes).unwrap();
                let hash = upload(&mut db, &hoot, "");
                let session = catalog::read(&db.conn, &file_id(&hash)).unwrap().session;
                assert_eq!(session, format!("TXFOR Q1 ({})", i + 2));
                assert_eq!(upload(&mut db, &hoot, ""), hash);
            }
        }
    }

    #[test]
    fn anchors_are_automatic_independent_of_order_and_rebuilt_from_originals() {
        let root = tempfile::tempdir().unwrap();
        let mut db = Store::open(root.path()).unwrap();
        let a = root.path().join("a.wpilog");
        let b = root.path().join("b.wpilog");
        fixture::anchors(&a, 0, 0, true);
        fixture::anchors(&b, 100, 0, true);
        let target = upload(&mut db, &b, "Practice");
        assert_eq!(offset(&db, &target), None);
        let reference = upload(&mut db, &a, "Practice");
        let expected = (
            offset(&db, &target).unwrap(),
            offset(&db, &reference).unwrap(),
        );
        let check_evidence = |db: &Store| {
            let logs = db.reader().unwrap().catalog(None).unwrap().recordings;
            let reference = logs
                .values()
                .find(|r| r.alignment_method.as_deref() == Some("source_reference"))
                .unwrap();
            let matched = logs
                .values()
                .find(|r| r.alignment_method.as_deref() == Some("clock_anchor"))
                .unwrap();
            assert_eq!(
                matched.reference_source_id.as_ref(),
                Some(&reference.source_id)
            );
            assert_eq!(matched.residual_us, Some(0));
            assert!(matched.alignment_warning.is_none());
        };
        check_evidence(&db);
        db.conn.execute_batch("UPDATE alignments SET method=NULL, reference_source_id=NULL, residual_us=NULL, warning=NULL").unwrap();
        drop(db);
        let mut db = Store::open(root.path()).unwrap();
        check_evidence(&db);
        db.reprocess(&target).unwrap();
        check_evidence(&db);
        assert_eq!(expected.0 - expected.1, -100);
        assert!(expected.0 == 0 || expected.1 == 0);
        let preview = db
            .align(AlignmentRequest {
                reference_sha256: reference.clone(),
                sha256: target.clone(),
                proposal: None,
            })
            .unwrap();
        assert_eq!(preview.offset_us, Some(expected.0));
        assert_eq!(preview.method.as_deref(), Some("clock_anchor"));
        assert_eq!(preview.residual_us, Some(0));
        let entries = db.entries().unwrap();
        let backup = root.path().join("backup");
        db.backup(&backup).unwrap();
        drop(db);
        let restored = root.path().join("restored");
        Store::restore(&backup, &restored).unwrap();
        let db = Store::open(&restored).unwrap();
        assert_eq!(db.entries().unwrap(), entries);
        check_evidence(&db);
        assert_eq!(offset(&db, &target), Some(expected.0));
        assert_eq!(offset(&db, &reference), Some(expected.1));
    }

    #[test]
    fn numeric_and_event_diagnostics_cannot_set_the_clock() {
        let root = tempfile::tempdir().unwrap();
        let mut db = Store::open(root.path()).unwrap();
        let path = root.path().join("speed.wpilog");
        fixture::numeric(&path, 0);
        let reference_sha256 = upload(&mut db, &path, "Q5");
        fixture::numeric(&path, 100);
        let mut request = AlignmentRequest {
            reference_sha256,
            sha256: upload(&mut db, &path, "Q5"),
            proposal: Some(AlignmentProposal::ManualEvent {
                target_time_us: 111,
                reference_time_us: 10,
            }),
        };
        assert_eq!(
            db.align(request.clone()).unwrap_err().code,
            "invalid_alignment"
        );
        request.proposal = Some(AlignmentProposal::ManualEvent {
            target_time_us: 110,
            reference_time_us: 10,
        });
        let manual = db.align(request.clone()).unwrap();
        assert_eq!(manual.offset_us, Some(-100));
        assert_eq!(manual.method.as_deref(), Some("manual_event"));
        request.proposal = Some(AlignmentProposal::Correlation {
            name: "speed".into(),
            declared_type: "double".into(),
            min_offset_us: -120,
            max_offset_us: -80,
            step_us: 10,
        });
        let correlation = db.align(request.clone()).unwrap();
        assert_eq!(correlation.offset_us, Some(-100));
        assert_eq!(correlation.overlap, Some(6));
        assert!(correlation.similarity.unwrap().parse::<f64>().unwrap() > 0.99999);
        assert_eq!(offset(&db, &request.sha256), None);
        assert_eq!(offset(&db, &request.reference_sha256), None);
    }

    #[test]
    fn transitions_align_only_matching_logs_in_the_same_session() {
        let root = tempfile::tempdir().unwrap();
        let mut db = Store::open(root.path()).unwrap();
        let path = root.path().join("states.wpilog");
        fixture::transitions(&path, &[0, 10, 25, 50]);
        let reference_sha256 = upload(&mut db, &path, "Q5");
        fixture::transitions(&path, &[100, 110, 125, 150]);
        let mut request = AlignmentRequest {
            reference_sha256,
            sha256: upload(&mut db, &path, "Q5"),
            proposal: None,
        };
        let preview = db.align(request.clone()).unwrap();
        assert_eq!(preview.method.as_deref(), Some("state_transitions"));
        let base = offset(&db, &request.reference_sha256).unwrap();
        assert_eq!(preview.offset_us, Some(base - 100_000_000));
        assert_eq!(offset(&db, &request.sha256), preview.offset_us);
        fixture::transitions(&path, &[200, 210, 225, 250]);
        request.sha256 = upload(&mut db, &path, "Q6");
        assert_eq!(offset(&db, &request.sha256), None);
        assert_eq!(
            db.align(request.clone()).unwrap_err().code,
            "invalid_alignment"
        );
        fixture::transitions(&path, &[0, 2, 4, 6]);
        let unrelated = upload(&mut db, &path, "Q5");
        assert_eq!(offset(&db, &unrelated), None);
        let logs = db.reader().unwrap().catalog(None).unwrap().recordings;
        assert_eq!(
            logs[&unrelated].alignment_warning.as_deref(),
            Some("No matching clock evidence")
        );
        assert!(logs[&unrelated].residual_us.is_none());
        assert!(logs.values().any(
            |r| r.alignment_method.as_deref() == Some("state_transitions")
                && r.residual_us == Some(0)
        ));
        assert_eq!(offset(&db, &request.reference_sha256), Some(base));
        fixture::transitions(&path, &[0, 1, 2]);
        request.sha256 = upload(&mut db, &path, "Q5");
        let unmatched = db.align(request.clone()).unwrap();
        assert!(unmatched.offset_us.is_none() && !unmatched.warning.is_empty());
        assert_eq!(offset(&db, &request.sha256), None);
        assert_eq!(offset(&db, &request.reference_sha256), Some(base));
    }
}
