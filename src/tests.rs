use super::*;
mod scouting;
use crate::core::store::{QueryClock, QuerySelection, Timestamps};
use serde_json::json;
use std::fs;

fn info(filename: &str) -> Upload {
    Upload {
        robot: "Test".into(),
        team: Some(2713),
        season: Some(2026),
        session: "Q1".into(),
        filename: filename.into(),
    }
}

#[test]
fn reprocess_preserves_metadata_and_other_sources_and_checks_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let path = dir.path().join("data.wpilog");
    fixture::fixture(&path, false);
    let wpilog = db
        .upload(info("data.wpilog"), &fs::read(path).unwrap())
        .unwrap();
    let hoot = db
        .upload(
            info("data.hoot"),
            include_bytes!("../tests/fixtures/typed-collisions.hoot"),
        )
        .unwrap();
    let text = db
        .upload(
            info("text.hoot"),
            include_bytes!("../tests/fixtures/text-states.hoot"),
        )
        .unwrap();
    let mut edit = db.entries().unwrap().remove(0);
    let expected = edit.metadata.clone();
    edit.metadata.notes = "preserve".into();
    edit.metadata.knowledge = "new ratio".into();
    db.edit(edit, &expected).unwrap();
    let entries = db.entries().unwrap();
    let reader = db.reader().unwrap();
    let summary = || {
        reader.query("SELECT source_id, count(*), count(DISTINCT source_sequence),
        sum(value_double), count(value_varchar), count(value_bigint) FROM records GROUP BY source_id ORDER BY source_id").unwrap()
    };
    let before = summary();
    let summaries = || {
        reader.query("SELECT source_id, field_id, sample_count, first_us, last_us, finite_count,
        min_value, max_value, mean_value, min_bigint, max_bigint FROM signal_summaries ORDER BY source_id, field_id").unwrap().rows
    };
    let initial = summaries();
    let raw = reader
        .query(
            "SELECT source_id,field_id,count(*),min(source_time_us),max(source_time_us)
        FROM records GROUP BY source_id,field_id ORDER BY source_id,field_id",
        )
        .unwrap();
    assert_eq!(initial.len(), raw.rows.len());
    for (stats, samples) in initial.iter().zip(raw.rows) {
        assert_eq!(&stats[..5], samples);
    }
    for receipt in [&wpilog, &hoot, &text, &hoot] {
        let update = db.reprocess(&receipt.sha256).unwrap();
        assert_eq!(update.observations, receipt.observations);
        assert_eq!(update.source_id, receipt.source_id);
        assert_eq!(summaries(), initial);
        assert_eq!(summary().rows, before.rows);
    }
    assert_ne!(summary().snapshot_id, before.snapshot_id);
    assert_eq!(db.entries().unwrap(), entries);
    let logs = json!(db.reader().unwrap().catalog(None).unwrap().recordings);
    let d = &logs[&hoot.sha256];
    assert_eq!(d["declarations"], 11);
    assert_eq!(d["decoder_revision"], d["current_revision"]);
    assert!(d["unsupported_frames"].as_u64().unwrap() > 0);
    assert!(d["out_of_order_frames"].as_u64().unwrap() > 0);
    assert_eq!(d["recovered_tail"], true);
    assert!(logs[&wpilog.sha256]["unsupported_frames"].is_null());
    let details = reader
        .query("SELECT report_json FROM import_diagnostics WHERE declarations=11")
        .unwrap();
    let report: serde_json::Value =
        serde_json::from_str(details.rows[0][0].as_str().unwrap()).unwrap();
    assert!(report["recovered_tail"].is_object());
    assert!(!report["unsupported_frames"].as_array().unwrap().is_empty());
    let version = summary().snapshot_id;
    fs::write(
        dir.path()
            .join("originals")
            .join(format!("{}.hoot", hoot.sha256)),
        b"damaged",
    )
    .unwrap();
    assert_eq!(
        db.reprocess(&hoot.sha256).unwrap_err().code,
        "hash_mismatch"
    );
    assert_eq!(db.reprocess("missing").unwrap_err().code, "not_found");
    assert_eq!(summary().snapshot_id, version);
    assert_eq!(summary().rows, before.rows);
}

#[test]
fn backups_and_other_libraries_are_untouched_by_startup() {
    for marker in [
        "catalog.sqlite",
        "lake.duckdb",
        "manifest.json",
        "other.duckdb",
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(marker), b"sentinel").unwrap();
        let auth = auth::Options::default().open(dir.path(), 8787);
        assert_eq!(auth.err().unwrap().code, "invalid_directory");
        assert_eq!(
            Store::open(dir.path()).err().unwrap().code,
            "invalid_directory"
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        assert_eq!(fs::read(dir.path().join(marker)).unwrap(), b"sentinel");
    }
}

#[test]
fn hoot_keeps_typed_values_and_repeated_timestamps() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let receipt = db
        .upload(
            info("typed.hoot"),
            include_bytes!("../tests/fixtures/typed-collisions.hoot"),
        )
        .unwrap();
    assert_eq!(receipt.observations, 8211);
    let reader = db.reader().unwrap();
    let totals = reader
        .query(
            "SELECT count(*), count(DISTINCT source_sequence), count(DISTINCT declared_type)
        FROM records",
        )
        .unwrap();
    assert_eq!(json!(totals.rows), json!([["8211", "8211", "11"]]));
    let doubles = reader
        .query(
            "SELECT count(*), min(value_double), max(value_double), count(DISTINCT value_double)
        FROM records WHERE name='value4'",
        )
        .unwrap();
    assert_eq!(json!(doubles.rows), json!([["8201", -2.5, 4099.0, "4101"]]));
}

#[test]
fn typed_samples_survive_reopen_and_duplicate_upload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.wpilog");
    fixture::fixture(&path, false);
    let bytes = fs::read(path).unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let receipt = db.upload(info("x.wpilog"), &bytes).unwrap();
    assert_eq!(receipt.observations, 6);
    drop(db);
    let mut db = Store::open(dir.path()).unwrap();
    assert!(db.upload(info("renamed.wpilog"), &bytes).unwrap().duplicate);
    let other = Upload {
        session: "Q2".into(),
        ..info("other.wpilog")
    };
    assert_eq!(
        db.upload(other, &bytes).err().unwrap().code,
        "assignment_conflict"
    );
    let originals = fs::read_dir(dir.path().join("originals"))
        .unwrap()
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(originals.len(), 1);
    assert_eq!(fs::read(originals[0].path()).unwrap(), bytes);
    let rows=db.reader().unwrap().query("SELECT name, source_time_us, value_bigint, value_bigint_list, value_double, session_time_us FROM records ORDER BY source_sequence").unwrap().rows;
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0][2], "9007199254740993");
    assert_eq!(rows[1][2], "42");
    assert_eq!(rows[0][1], rows[1][1]);
    assert_eq!(rows[2][3], json!(["1", "9223372036854775807"]));
    assert_eq!(rows[5][0], "/reused");
    assert_eq!(rows[5][4], 1.5);
    assert!(rows.iter().all(|r| r[5].is_null()));
    let totals = db
        .reader()
        .unwrap()
        .query(
            "SELECT name, sample_count, finite_count, min_bigint, max_bigint
         FROM signal_summaries WHERE name IN ('/value', '/array', '/reused') ORDER BY name",
        )
        .unwrap();
    assert_eq!(
        json!(totals.rows),
        json!([
            ["/array", "1", "0", null, null],
            ["/reused", "1", "1", null, null],
            ["/value", "2", "2", "42", "9007199254740993"]
        ])
    );
}

#[test]
fn summaries_keep_timestamp_ties_and_exclude_nonfinite_values_from_statistics() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("numeric.wpilog");
    fixture::metadata_fixture(
        &path,
        &[
            ("x", "double", f64::NAN.to_le_bytes().to_vec()),
            ("y", "float", f32::NEG_INFINITY.to_le_bytes().to_vec()),
            ("z", "float", 0.25f32.to_le_bytes().to_vec()),
        ],
    );
    let mut bytes = fs::read(path).unwrap();
    for (time, value) in [(8, 1.0f64), (8, 3.0), (20, f64::INFINITY)] {
        bytes.extend([0, 1, 8, time]);
        bytes.extend(value.to_le_bytes());
    }
    let mut db = Store::open(dir.path()).unwrap();
    db.upload(info("numeric.wpilog"), &bytes).unwrap();
    let rows = db.reader().unwrap().query(
        "SELECT name, sample_count, first_us, last_us, finite_count, min_value, max_value, mean_value
         FROM signal_summaries ORDER BY name",
    ).unwrap().rows;
    assert_eq!(
        json!(rows),
        json!([
            ["x", "4", "8", "20", "2", 1.0, 3.0, 2.0],
            ["y", "1", "10", "10", "0", null, null, null],
            ["z", "1", "10", "10", "1", 0.25, 0.25, 0.25]
        ])
    );
}

#[test]
fn wpilog_batches_keep_source_order_and_rollback_on_a_late_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let path = dir.path().join("blocks.wpilog");
    fixture::metadata_fixture(
        &path,
        &[
            ("/DriverStation/EventName", "string", b"TEST".to_vec()),
            ("/FMSInfo/MatchType", "int64", 2_i64.to_le_bytes().to_vec()),
            (
                "/FMSInfo/MatchNumber",
                "int64",
                1_i64.to_le_bytes().to_vec(),
            ),
            ("/flags", "boolean[]", vec![]),
        ],
    );
    let mut bytes = fs::read(path).unwrap();
    // Cross both DuckDB vector and decoder boundaries, with timestamp ties.
    for _ in 4..32_768 {
        bytes.extend([0, 4, 2, 10, 1, 0]);
    }
    let mut invalid = bytes.clone();
    invalid.extend([0, 3, 1, 2, 0]); // malformed integer after a complete block
    assert_eq!(
        db.upload(info("bad.wpilog"), &invalid).unwrap_err().code,
        "decode"
    );
    let reader = db.reader().unwrap();
    assert_eq!(
        reader
            .query("SELECT count(*) FROM telemetry.samples")
            .unwrap()
            .rows[0][0],
        "0"
    );

    bytes.extend([0, 1, 5, 2]);
    bytes.extend(b"TXFOR");
    bytes.extend([0, 3, 8, 3]);
    bytes.extend(7_i64.to_le_bytes());
    bytes.extend([0, 4, 0, 15]);
    let mut upload = info("blocks.wpilog");
    upload.session.clear();
    let receipt = db.upload(upload, &bytes).unwrap();
    assert_eq!(receipt.session, "TXFOR Q7");
    assert_eq!(receipt.observations, 32_771);
    let bounds = reader
        .query("SELECT start_us, end_us, event_code FROM sources")
        .unwrap();
    assert_eq!(json!(bounds.rows), json!([["2", "15", "2026txfor"]]));
    let rows = reader
        .query(
            "SELECT source_sequence, value_boolean_list, value_varchar, value_bigint
         FROM records WHERE source_sequence=3 OR source_sequence>=32767 ORDER BY source_sequence",
        )
        .unwrap()
        .rows;
    assert_eq!(
        json!(rows),
        json!([
            ["3", [], null, null],
            ["32767", [true, false], null, null],
            ["32768", null, "TXFOR", null],
            ["32769", null, null, "7"],
            ["32770", [], null, null]
        ])
    );
}

#[test]
fn wpilog_batches_preserve_all_payload_types() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let path = dir.path().join("typed.wpilog");
    fixture::metadata_fixture(
        &path,
        &[
            ("b", "boolean", vec![1]),
            ("i", "int64", i64::MIN.to_le_bytes().to_vec()),
            ("f", "float", 0.5_f32.to_le_bytes().to_vec()),
            ("d", "double", 1.25_f64.to_le_bytes().to_vec()),
            ("s", "json", b"{}".to_vec()),
            ("raw", "struct:Unknown", vec![0, 255]),
            ("bs", "boolean[]", vec![0, 1]),
            ("is", "int64[]", i64::MAX.to_le_bytes().to_vec()),
            ("fs", "float[]", 0.25_f32.to_le_bytes().to_vec()),
            ("ds", "double[]", 1.5_f64.to_le_bytes().to_vec()),
            (
                "ss",
                "string[]",
                vec![2, 0, 0, 0, 1, 0, 0, 0, b'a', 0, 0, 0, 0],
            ),
        ],
    );
    db.upload(info("typed.wpilog"), &fs::read(path).unwrap())
        .unwrap();
    let rows = db.reader().unwrap().query(
        "SELECT value_boolean, value_bigint, value_float, value_double, value_varchar, value_blob,
                value_boolean_list, value_bigint_list, value_float_list, value_double_list,
                value_varchar_list FROM records ORDER BY source_sequence"
    ).unwrap().rows;
    let expected = json!([
        true,
        "-9223372036854775808",
        0.5,
        1.25,
        "{}",
        "AP8=",
        [false, true],
        ["9223372036854775807"],
        [0.25],
        [1.5],
        ["a", ""]
    ]);
    assert_eq!(rows.len(), 11);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row[i], expected[i]);
        assert_eq!(row.iter().filter(|v| !v.is_null()).count(), 1);
    }
}

#[test]
fn builder_scopes_updates_and_carries_only_past_values() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let path = dir.path().join("fields.wpilog");
    fixture::fixture(&path, false);
    db.upload(info("fields.wpilog"), &fs::read(&path).unwrap())
        .unwrap();
    let reader = db.reader().unwrap();
    let ids = reader
        .query("SELECT field_id FROM fields ORDER BY lifecycle")
        .unwrap()
        .rows;
    let id = |i: usize| ids[i][0].as_str().unwrap().to_owned();
    let build = |field_ids, timestamps, carry| {
        reader.build_query(QuerySelection {
            clock: QueryClock::Log,
            field_ids,
            timestamps,
            carry,
            allow_multiple_sources: false,
        })
    };
    let run = |ids, timestamps, carry| {
        let q = build(ids, timestamps, carry).unwrap();
        let result = reader.query(&q.sql).unwrap();
        assert_eq!(result.snapshot_id, q.snapshot_id);
        json!(result.rows)
    };
    let both = vec![id(0), id(4)];
    // Schema declarations can be logged once. Putting one first must not
    // suppress measurements at the other timestamps in a default preview.
    let default_selection = serde_json::from_value(json!({
        "field_ids": [id(3), id(0), id(4)]
    }))
    .unwrap();
    let built = reader.build_query(default_selection).unwrap();
    let preview = reader.query(&built.sql).unwrap();
    assert_eq!(preview.columns.len(), 4);
    assert_eq!(preview.rows.len(), 3);
    assert_eq!(preview.rows[0][2], "42");
    assert!(preview.rows[0][1].is_null());
    assert_eq!(preview.rows[1][0], "12");
    assert!(!preview.rows[1][1].is_null());
    assert_eq!(preview.rows[2][1], preview.rows[1][1]);
    assert_eq!(preview.rows[2][2], "42");
    assert_eq!(preview.rows[2][3], 1.5);
    assert_eq!(
        run(vec![id(3), id(0), id(4)], Timestamps::First, false)
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let carried = build(both.clone(), Timestamps::First, true).unwrap();
    let result = reader.query(&carried.sql).unwrap();
    assert_eq!(result.columns.len(), 3);
    assert_eq!(result.columns[2].name, "/reused");
    assert!(result.rows[0][2].is_null());
    assert_eq!(
        run(both.clone(), Timestamps::First, false),
        json!([["10", "42", null]])
    );
    assert_eq!(
        run(both.clone(), Timestamps::Any, false),
        json!([["10", "42", null], ["14", null, 1.5]])
    );
    assert_eq!(
        run(both, Timestamps::Any, true),
        json!([["10", "42", null], ["14", "42", 1.5]])
    );
    assert_eq!(
        run(vec![id(4), id(0), id(1)], Timestamps::First, true),
        json!([["14", 1.5, "42", ["1", "9223372036854775807"]]])
    );
    for fields in [
        vec![],
        vec![id(0), id(0)],
        (0..11).map(|i| i.to_string()).collect(),
    ] {
        assert_eq!(
            build(fields, Timestamps::First, false).err().unwrap().code,
            "invalid_arguments"
        );
    }
    assert_eq!(
        build(vec!["unknown".into()], Timestamps::First, false)
            .err()
            .unwrap()
            .code,
        "not_found"
    );
}

#[test]
fn aligned_example_uses_one_clock_until_a_pair_is_available() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let reader = db.reader().unwrap();
    let samples = || {
        reader
            .query(include_str!("web/aligned_samples.sql"))
            .unwrap()
            .rows
    };
    assert!(samples().is_empty());
    db.upload(info("a.hoot"), HOOT).unwrap();
    let single = samples();
    assert_eq!(single.len(), 2);
    assert_eq!(single[0][3], "937511");
    assert_eq!(single[1][3], "968018");
    assert!(single.iter().all(|r| r[2] == "a.hoot" && r[4].is_null()));

    let path = dir.path().join("clock.wpilog");
    let clock = |epoch: i64| {
        let anchor = (
            "/SystemStats/EpochTimeMicros",
            "int64",
            epoch.to_le_bytes().to_vec(),
        );
        fixture::metadata_fixture(
            &path,
            &[
                ("/SystemStats/SystemTimeValid", "boolean", vec![1]),
                anchor.clone(),
                anchor,
            ],
        );
        // The earlier recording alone could fill the entire preview.
        let mut bytes = fs::read(&path).unwrap();
        for t in 11..=115 {
            bytes.extend([0, 1, 1, t, 1]); // SystemTimeValid stays true.
        }
        bytes
    };
    let second = |name| Upload {
        session: "Q2".into(),
        ..info(name)
    };
    db.upload(second("b.wpilog"), &clock(1_000_000)).unwrap();
    assert_eq!(samples(), single);
    db.upload(second("c.wpilog"), &clock(1_000_100)).unwrap();
    let aligned = samples();
    assert_eq!(aligned.len(), 100);
    assert!(aligned.iter().all(|r| r[1] == "Q2" && !r[4].is_null()));
    assert!(aligned[..50].iter().all(|r| r[2] == "b.wpilog"));
    assert!(aligned[50..].iter().all(|r| r[2] == "c.wpilog"));
    let time = |i: usize| aligned[i][4].as_str().unwrap().parse::<i64>().unwrap();
    assert_eq!(time(50) - time(0), 100);
    fixture::fixture(&path, false);
    db.upload(second("unmatched.wpilog"), &fs::read(&path).unwrap())
        .unwrap();
    assert_eq!(samples(), aligned);
    let field = |file: &str, name: &str| {
        reader.query(&format!(
        "SELECT field_id FROM fields JOIN sources USING(source_id) WHERE filename='{file}' AND name='{name}'"
    )).unwrap().rows[0][0].as_str().unwrap().to_owned()
    };
    let flag = "/SystemStats/SystemTimeValid";
    let defaults = serde_json::from_value(json!({
        "field_ids":[field("c.wpilog",flag),field("b.wpilog",flag)]
    }))
    .unwrap();
    assert_eq!(
        reader.build_query(defaults).err().unwrap().code,
        "multiple_sources"
    );
    let pair = |other| {
        reader.build_query(QuerySelection {
            clock: QueryClock::Log,
            field_ids: vec![field("c.wpilog", flag), other],
            timestamps: Timestamps::First,
            carry: true,
            allow_multiple_sources: true,
        })
    };
    let built = pair(field("b.wpilog", flag)).unwrap();
    assert_eq!(built.clock, "session_time_us");
    let names: Vec<_> = built.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, [flag, &format!("{flag}_2")]);
    let paired = reader.query(&built.sql).unwrap();
    assert_eq!(paired.rows.len(), 100);
    assert_eq!(paired.rows[0][0], aligned[50][4]);
    assert_eq!(paired.rows[0][1], true);
    assert_eq!(paired.rows[0][2], true);
    assert_eq!(paired.columns.len(), 3);
    assert_eq!(paired.rows[6][2], true);
    assert_eq!(
        pair(field("unmatched.wpilog", "/value"))
            .err()
            .unwrap()
            .code,
        "unaligned"
    );
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn gzip_upload_checks_decoded_size_and_integrity() {
    let raw = [7; 4096];
    let mut compressed = gzip(&raw);
    assert_eq!(decode_upload(&compressed, raw.len()).unwrap(), raw);
    assert_eq!(
        decode_upload(&compressed, raw.len() - 1).unwrap_err().code,
        "upload_too_large"
    );
    compressed.pop();
    assert!(decode_upload(&compressed, raw.len()).is_err());
    let mut extra = gzip(&raw);
    extra.extend(gzip(b"more"));
    assert!(decode_upload(&extra, raw.len()).is_err());
}

#[tokio::test]
async fn gzip_upload_preserves_original_and_deduplicates_raw_retry() {
    use tower::ServiceExt;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("input.wpilog");
    fixture::fixture(&path, false);
    let raw = fs::read(path).unwrap();
    let router = App::new(
        Store::open(root.path()).unwrap(),
        auth::Auth::local(root.path(), TOKEN).unwrap(),
        None,
    )
    .unwrap()
    .router("");
    let post = |encoding: Option<&str>, bytes: Vec<u8>| {
        let mut req = Request::post("/api/logs?robot=Test&filename=test.wpilog")
            .header("authorization", AUTH);
        if let Some(encoding) = encoding {
            req = req.header("content-encoding", encoding);
        }
        router
            .clone()
            .oneshot(req.body(axum::body::Body::from(bytes)).unwrap())
    };
    assert_eq!(
        post(Some("gzip, br"), raw.clone()).await.unwrap().status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert_eq!(
        post(Some("gzip"), raw.clone()).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    for (encoding, body, duplicate) in
        [(Some("GZip"), gzip(&raw), false), (None, raw.clone(), true)]
    {
        let response = post(encoding, body).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let receipt: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(receipt["duplicate"], duplicate);
        let hash = receipt["sha256"].as_str().unwrap();
        assert_eq!(
            fs::read(root.path().join("originals").join(format!("{hash}.wpilog"))).unwrap(),
            raw
        );
    }
}

#[tokio::test]
async fn browser_upload_derives_the_session_and_exposes_read_only_recordings() {
    use tower::ServiceExt;
    let root = tempfile::tempdir().unwrap();
    let cloud = "http://127.0.0.1:8788";
    let app = App::new(
        Store::open(root.path()).unwrap(),
        auth::Auth::local(root.path(), TOKEN).unwrap(),
        Some(Remote::new(cloud, TOKEN).unwrap()),
    )
    .unwrap();
    let router = app.clone().router("");
    let post = |path: &'static str, payload: &'static [u8]| {
        let router = router.clone();
        async move {
            let response = router
                .oneshot(
                    Request::post(path)
                        .header("authorization", AUTH)
                        .body(axum::body::Body::from(payload))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), 65536).await.unwrap();
            (
                status,
                serde_json::from_slice::<serde_json::Value>(&body).ok(),
            )
        }
    };
    let (status, receipt) = post("/api/logs?robot=Test&filename=MAREA_Q5_rio.hoot", HOOT).await;
    assert_eq!(status, StatusCode::OK);
    let receipt = receipt.unwrap();
    assert_eq!(receipt["session"], "MAREA Q5");
    let (_, duplicate) = post("/api/logs?robot=Test&filename=renamed.hoot", HOOT).await;
    let duplicate = duplicate.unwrap();
    assert_eq!(duplicate["session"], "MAREA Q5");
    assert_eq!(duplicate["duplicate"], true);
    assert_eq!(
        post("/api/logs?robot=Test&filename=x.hoot&offset_us=0", HOOT)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    // A concurrent upload reserves the writer for the entire request.
    let _writer = app.db.lock().await;
    assert_eq!(
        post("/api/catalog", b"x").await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let (status, data) = post("/api/catalog", &[]).await;
    assert_eq!(status, StatusCode::OK);
    let data = data.unwrap();
    assert_eq!(data["cloud"], cloud);
    assert_eq!(data["uploads"].as_array().unwrap().len(), 1);
    assert_eq!(data["uploads"][0]["sha256"], receipt["sha256"]);
    assert_eq!(data["uploads"][0]["status"], "pending");
    assert_eq!(data["entries"].as_array().unwrap().len(), 1);
    assert_eq!(data["entries"][0]["sha256"], receipt["sha256"]);
    assert!(data["entries"][0]["metadata"].get("offset_us").is_none());
    let recording = &data["recordings"][receipt["sha256"].as_str().unwrap()];
    assert_eq!(recording["observations"], 2);
    assert_eq!(recording["duration_us"], 30507);
    assert_eq!(recording["source_id"], receipt["source_id"]);
    assert_eq!(recording["event"], "MAREA");
    assert_eq!(recording["source_label"], "Simulation");
    assert_eq!(recording.get("offset_us"), Some(&json!(null)));
}

#[test]
fn event_keys_follow_the_log_and_session_edits() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let path = dir.path().join("event.wpilog");
    fixture::metadata_fixture(
        &path,
        &[
            ("/DriverStation/EventName", "string", b"TXFOR".to_vec()),
            (
                "/SystemStats/EpochTimeMicros",
                "int64",
                1_774_000_000_000_000_i64.to_le_bytes().to_vec(),
            ),
        ],
    );
    let no_season = |filename| Upload {
        season: None,
        ..info(filename)
    };
    let receipt = db
        .upload(no_season("log.wpilog"), &fs::read(path).unwrap())
        .unwrap();
    db.upload(no_season("TXFOR_Q1_rio_2026-03-21_09-30-00.hoot"), HOOT)
        .unwrap();
    let reader = db.reader().unwrap();
    let events = || {
        json!(
            reader
                .query("SELECT DISTINCT event, event_code FROM records")
                .unwrap()
                .rows
        )
    };
    assert_eq!(events(), json!([["TXFOR", "2026txfor"]]));
    let catalog = reader.catalog(None).unwrap();
    assert!(catalog.cloud.is_none() && catalog.uploads.is_empty());
    assert_eq!(
        json!(catalog.recordings[&receipt.sha256])["event_code"],
        "2026txfor"
    );
    let original = db.entries().unwrap().remove(0);
    assert_eq!(original.metadata.event_code, None);
    let mut edit = original.clone();
    edit.metadata.event = Some("FIT District Fort Worth Event".into());
    edit.metadata.event_code = Some("2026TXFOR".into());
    let edited = db.edit(edit, &original.metadata).unwrap();
    assert_eq!(edited.metadata.event_code.as_deref(), Some("2026txfor"));
    assert_eq!(
        events(),
        json!([["FIT District Fort Worth Event", "2026txfor"]])
    );
    let refreshed = reader.catalog(None).unwrap();
    assert_eq!(refreshed.entries.len(), 2);
    for entry in &refreshed.entries {
        assert_eq!(entry.metadata, edited.metadata);
        assert_eq!(
            json!(refreshed.recordings[&entry.sha256])["event"],
            "FIT District Fort Worth Event"
        );
    }
    let mut invalid = edited.clone();
    invalid.metadata.event_code = Some("2026 Fort Worth".into());
    assert_eq!(
        db.edit(invalid, &edited.metadata).unwrap_err().code,
        "invalid_metadata"
    );
    db.edit(original, &edited.metadata).unwrap();
    assert_eq!(events(), json!([["TXFOR", "2026txfor"]]));
}

#[test]
fn filename_event_keys_use_a_single_known_year() {
    for (name, expected) in [
        ("akit_26-03-21_09-30-00_txfor_q1.wpilog", Some("2026txfor")),
        ("2026TXFOR_Q1.wpilog", Some("2026txfor")),
        (
            "TXCMP2_QM1_rio_2026-04-01_10-00-00.wpilog",
            Some("2026txcmp2"),
        ),
        ("TXFOR_Q1.wpilog", None),
        ("practice.wpilog", None),
    ] {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("fixture.wpilog");
        fixture::fixture(&file, false);
        let mut db = Store::open(root.path()).unwrap();
        db.upload(
            Upload {
                season: None,
                ..info(name)
            },
            &fs::read(&file).unwrap(),
        )
        .unwrap();
        let rows = db
            .reader()
            .unwrap()
            .query("SELECT event_code FROM sources")
            .unwrap()
            .rows;
        assert_eq!(rows[0][0], json!(expected), "{name}");
    }
}

#[test]
fn failed_upload_rolls_back_declarations_and_samples() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let path = dir.path().join("bad.wpilog");
    fixture::metadata_fixture(&path, &[("/bad", "double", vec![0])]);
    assert!(
        db.upload(info("bad.wpilog"), &fs::read(path).unwrap())
            .is_err()
    );
    for table in [
        "records",
        "sources",
        "fields",
        "telemetry.samples",
        "telemetry.field_stats",
    ] {
        assert_eq!(
            db.reader()
                .unwrap()
                .query(&format!("SELECT count(*) FROM {table}"))
                .unwrap()
                .rows[0][0],
            "0"
        );
    }
    assert_eq!(
        fs::read_dir(dir.path().join("originals")).unwrap().count(),
        0
    );
}

#[test]
fn single_hoot_keeps_source_time_without_claiming_alignment() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let upload = info("test.hoot");
    db.upload(
        upload,
        include_bytes!("../tests/fixtures/synthetic-two-double.hoot"),
    )
    .unwrap();
    let rows=db.reader().unwrap().query("SELECT source_time_us, session_time_us, value_double FROM records ORDER BY source_time_us").unwrap().rows;
    assert_eq!(
        json!(rows),
        json!([["937511", null, 1.0], ["968018", null, 2.0]])
    );
}

#[test]
fn hoot_can_fd_devices_sharing_an_id_keep_distinct_signals() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    db.upload(
        info("devices.hoot"),
        include_bytes!("../tests/fixtures/can-fd-devices.hoot"),
    )
    .unwrap();
    drop(db);
    let db = Store::open(dir.path()).unwrap();
    let rows = db
        .reader()
        .unwrap()
        .query(
            "SELECT name, source_time_us, value_double, value_varchar FROM records
             WHERE name IN ('cancoder_7_position', 'cancoder_7_absolute_position',
                 'cancoder_7_magnet_health', 'cancoder_7_supply_voltage',
                 'pigeon2_7_yaw', 'pigeon2_7_angular_velocity_z_world',
                 'pigeon2_7_supply_voltage')
             ORDER BY name",
        )
        .unwrap()
        .rows;
    assert_eq!(
        json!(rows),
        json!([
            ["cancoder_7_absolute_position", "21", 0.25, null],
            ["cancoder_7_magnet_health", "21", null, "Magnet_Green"],
            ["cancoder_7_position", "21", 0.125, null],
            ["cancoder_7_supply_voltage", "21", 12.0, null],
            ["pigeon2_7_angular_velocity_z_world", "21", -2.0, null],
            ["pigeon2_7_supply_voltage", "21", 11.0, null],
            ["pigeon2_7_yaw", "21", 90.0, null]
        ])
    );
}

#[test]
fn hoot_text_preserves_repeats_collisions_and_source_identity() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = include_bytes!("../tests/fixtures/text-states.hoot");
    let mut db = Store::open(dir.path()).unwrap();
    let first = db.upload(info("first.hoot"), bytes).unwrap();
    assert_eq!(first.observations, 6);
    drop(db);
    let mut db = Store::open(dir.path()).unwrap();
    assert!(db.upload(info("again.hoot"), bytes).unwrap().duplicate);
    let mut other = bytes.to_vec();
    other[..3].copy_from_slice(b"can");
    let second = db.upload(info("second.hoot"), &other).unwrap();
    let reader = db.reader().unwrap();
    let rows = reader
        .query(
            "SELECT source_id, name, source_sequence, source_time_us, value_varchar, value_double
         FROM records ORDER BY filename, source_sequence",
        )
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 12);
    // Hoot normalizes the fixture's encoded timestamps by adding one microsecond.
    for (source, part) in [first.source_id, second.source_id]
        .iter()
        .zip(rows.chunks(6))
    {
        assert_eq!(
            json!(part),
            json!([
                [source, "left", "0", "8", "Enabled", null],
                [source, "right", "1", "8", "Enabled", null],
                [source, "left", "2", "8", "Enabled", null],
                [source, "left", "3", "8", "Disabled", null],
                [source, "right", "4", "4", "Disabled", null],
                [source, "left", "5", "9", "Enabled", null]
            ])
        );
    }
    for (table, count) in [
        ("string_keys", "8"),
        ("hoot_strings", "12"),
        ("clock_inputs", "12"),
        ("samples", "0"),
    ] {
        let query = format!("SELECT count(*) FROM telemetry.{table}");
        assert_eq!(reader.query(&query).unwrap().rows[0][0], count);
    }
}

#[test]
fn hoot_doubles_keep_their_source_and_sequence_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let first = db.upload(info("a.hoot"), HOOT).unwrap();
    drop(db);
    let mut db = Store::open(dir.path()).unwrap();
    let mut other = HOOT.to_vec();
    other[..64].fill(0);
    other[..3].copy_from_slice(b"rio");
    let second = db.upload(info("b.hoot"), &other).unwrap();
    assert!(db.upload(info("again.hoot"), HOOT).unwrap().duplicate);
    let rows = db.reader().unwrap().query(
        "SELECT filename, source_id, name, source_sequence, source_time_us, value_double, value_bigint
         FROM records ORDER BY filename, source_sequence"
    ).unwrap().rows;
    assert_eq!(
        json!(rows),
        json!([
            ["a.hoot", first.source_id, "x", "0", "937511", 1.0, null],
            ["a.hoot", first.source_id, "x", "1", "968018", 2.0, null],
            ["b.hoot", second.source_id, "x", "0", "937511", 1.0, null],
            ["b.hoot", second.source_id, "x", "1", "968018", 2.0, null]
        ])
    );
    use crate::core::store::{AlignmentProposal, AlignmentRequest};
    let preview = db
        .align(AlignmentRequest {
            sha256: second.sha256,
            reference_sha256: first.sha256,
            proposal: Some(AlignmentProposal::ManualEvent {
                target_time_us: 968018,
                reference_time_us: 937511,
            }),
        })
        .unwrap();
    assert_eq!(preview.offset_us, Some(-30507));
}

#[test]
fn processing_timeout_does_not_ask_the_browser_to_replay_the_post() {
    let response = reply::<()>(Err(Error::new("timeout", "Operation deadline exceeded")));
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[test]
fn periods_resolve_ties_and_end_after_last_sample() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let path = dir.path().join("flags.wpilog");
    fixture::metadata_fixture(
        &path,
        &[
            ("/DriverStation/Enabled", "boolean", vec![0]),
            ("/DriverStation/Autonomous", "boolean", vec![1]),
            ("/DriverStation/Enabled", "boolean", vec![1]),
            (
                "/DriverStation/MatchNumber",
                "int64",
                17_i64.to_le_bytes().to_vec(),
            ),
        ],
    );
    let mut data = fs::read(path).unwrap();
    for (entry, t, value) in [(2, 12, 0), (3, 16, 0), (3, 17, 0)] {
        data.extend([0, entry, 1, t, value]);
    }
    db.upload(info("flags.wpilog"), &data).unwrap();
    let rows=db.reader().unwrap().query("SELECT mode, periods.start_us, stop_us, match_number FROM periods JOIN sources USING(source_id) ORDER BY periods.start_us").unwrap().rows;
    assert_eq!(
        json!(rows),
        json!([
            ["auto", "10", "12", "17"],
            ["teleop", "12", "16", "17"],
            ["disabled", "16", "18", "17"]
        ])
    );
}

#[tokio::test]
async fn request_limits_and_sql_policy() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(
        Store::open(dir.path()).unwrap(),
        auth::Auth::local(dir.path(), TOKEN).unwrap(),
        None,
    )
    .unwrap();
    use tower::ServiceExt;
    let router = app.clone().router("");
    let send = |auth, body: &'static str| {
        let router = router.clone();
        async move {
            router
                .oneshot(
                    Request::post("/api/query")
                        .header("authorization", auth)
                        .body(axum::body::Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap()
        }
    };
    assert_eq!(
        send("invalid", "SELECT 1").await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(AUTH, "DELETE FROM sources").await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(AUTH, "SELECT * FROM read_csv('x')").await.status(),
        StatusCode::BAD_REQUEST
    );
    let reply = send(AUTH, "SELECT * FROM range(1001)").await;
    assert_eq!(reply.status(), StatusCode::OK);
    let data: serde_json::Value =
        serde_json::from_slice(&to_bytes(reply.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(data["rows"].as_array().unwrap().len(), 1000);
    assert_eq!(data["complete"], false);
    let _writer = app.db.lock().await;
    assert_eq!(
        send(AUTH, "SELECT count(*) FROM sources").await.status(),
        StatusCode::OK
    );
    let _busy = app.readers[0].lock().await;
    assert_eq!(send(AUTH, "SELECT 1").await.status(), StatusCode::OK);
}

const TOKEN: &str = "native-test-token";
const AUTH: &str = "Bearer native-test-token";
const HOOT: &[u8] = include_bytes!("../tests/fixtures/synthetic-two-double.hoot");

fn with_notes(db: &mut Store) -> Entry {
    let mut entry = db.entries().unwrap().remove(0);
    let before = entry.metadata.clone();
    entry.metadata.notes = "New wheel".into();
    entry.metadata.knowledge = "x is the simulated voltage".into();
    entry.metadata.date = Some("2026-03-15".into());
    entry.metadata.event = Some("MAREA".into());
    entry.metadata.event_code = Some("2026marea".into());
    entry.metadata.match_number = Some(42);
    db.edit(entry, &before).unwrap()
}

#[test]
fn shared_metadata_and_offsets_survive_a_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session");
    let mut db = Store::open(&path).unwrap();
    db.upload(info("a.hoot"), HOOT).unwrap();
    let reader = db.reader().unwrap();
    let original = db.entries().unwrap().remove(0);
    let edited = with_notes(&mut db);
    assert_eq!(
        db.edit(original.clone(), &original.metadata)
            .unwrap_err()
            .code,
        "assignment_conflict"
    );
    let file = dir.path().join("x.wpilog");
    fixture::fixture(&file, false);
    db.upload(info("b.wpilog"), &fs::read(file).unwrap())
        .unwrap();
    let entries = db.entries().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0], edited);
    assert_eq!(entries[1].metadata, edited.metadata);
    let mut invalid = edited.clone();
    invalid.metadata.date = Some("2026-02-30".into());
    assert_eq!(
        db.edit(invalid, &edited.metadata).unwrap_err().code,
        "invalid_metadata"
    );
    let mut forged = json!(&edited);
    forged["metadata"]["offset_us"] = json!(i64::MAX);
    assert!(serde_json::from_value::<Entry>(forged).is_err());
    let sql = "SELECT name, session_time_us FROM records WHERE filename='a.hoot' ORDER BY source_sequence";
    let rows = reader.query(sql).unwrap().rows;
    assert_eq!(json!(rows), json!([["x", null], ["x", null]]));
    let ids = "SELECT robot_id, session_id, event, match_number, event_code FROM sources ORDER BY filename";
    let before = reader.query(ids).unwrap().rows;
    assert_eq!(before[0], before[1]);
    assert_eq!(before[0][2], "MAREA");
    assert_eq!(before[0][3], "42");
    assert_eq!(before[0][4], "2026marea");
    let summary = "SELECT event_code, sample_count, min_value, max_value, mean_value
                   FROM signal_summaries WHERE filename='a.hoot' AND name='x'";
    let summary_rows = reader.query(summary).unwrap().rows;
    assert_eq!(
        json!(summary_rows),
        json!([["2026marea", "2", 1.0, 2.0, 1.5]])
    );
    let archive = dir.path().join("archive");
    assert_eq!(db.backup(&archive).unwrap(), 2);
    assert!(db.backup(&archive).is_err());
    let restored = dir.path().join("restored");
    assert_eq!(Store::restore(&archive, &restored).unwrap(), 2);
    let restored = Store::open(&restored).unwrap();
    assert_eq!(restored.entries().unwrap(), entries);
    assert_eq!(restored.reader().unwrap().query(ids).unwrap().rows, before);
    assert_eq!(restored.reader().unwrap().query(sql).unwrap().rows, rows);
    assert_eq!(
        restored.reader().unwrap().query(summary).unwrap().rows,
        summary_rows
    );
    fs::write(
        archive
            .join("originals")
            .join(format!("{}.hoot", edited.sha256)),
        b"damaged",
    )
    .unwrap();
    let failed = dir.path().join("failed");
    assert_eq!(
        Store::restore(&archive, &failed).unwrap_err().code,
        "hash_mismatch"
    );
    assert!(!failed.exists());
}

#[tokio::test]
async fn cloud_push_verifies_originals_retries_and_protects_cloud_edits() {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let cloud = App::new(
        Store::open(&dir.path().join("cloud")).unwrap(),
        auth::Auth::local(dir.path(), TOKEN).unwrap(),
        None,
    )
    .unwrap();
    let router = cloud.clone().router("");
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let local = dir.path().join("laptop");
    let (mut db, remote, initial) = tokio::task::spawn_blocking(move || {
        let mut db = Store::open(&local).unwrap();
        db.upload(info("demo.hoot"), HOOT).unwrap();
        let entry = with_notes(&mut db);
        let remote = Remote::new(&url, TOKEN).unwrap();
        let denied = Remote::new(&url, "incorrect-test-token").unwrap();
        let catalog = db.reader().unwrap().catalog(Some(&remote)).unwrap();
        assert_eq!(catalog.uploads[0].status, "pending");
        assert_eq!(db.push(&denied).unwrap()[0].status, "failed");
        let file = local
            .join("originals")
            .join(format!("{}.hoot", entry.sha256));
        fs::write(&file, b"corrupted").unwrap();
        assert_eq!(db.push(&remote).unwrap()[0].status, "failed");
        fs::write(&file, HOOT).unwrap();
        let sent = db.push(&remote).unwrap();
        assert_eq!(sent[0].status, "uploaded", "{}", sent[0].message);
        drop(db);
        let mut db = Store::open(&local).unwrap();
        let catalog = db.reader().unwrap().catalog(Some(&remote)).unwrap();
        assert_eq!(catalog.uploads[0].status, "uploaded");
        // A matching manifest must not require a second file read.
        fs::remove_file(&file).unwrap();
        assert_eq!(db.push(&remote).unwrap()[0].status, "uploaded");
        fs::write(file, HOOT).unwrap();
        (db, remote, entry)
    })
    .await
    .unwrap();
    let mut cloud_db = cloud.db.lock().await;
    assert_eq!(cloud_db.entries().unwrap(), vec![initial.clone()]);
    assert_eq!(
        cloud_db
            .receive(initial.clone(), b"bad hash")
            .unwrap_err()
            .code,
        "hash_mismatch"
    );
    let mut changed = initial.clone();
    changed.metadata.notes = "Cloud correction".into();
    let saved = cloud_db.edit(changed, &initial.metadata).unwrap();
    drop(cloud_db);
    tokio::task::spawn_blocking(move || {
        assert_eq!(db.push(&remote).unwrap()[0].status, "conflict");
        db.edit(initial.clone(), &initial.metadata).unwrap();
        let mut local = initial.clone();
        local.metadata.notes = "New local note".into();
        db.edit(local, &initial.metadata).unwrap();
        let catalog = db.reader().unwrap().catalog(Some(&remote)).unwrap();
        assert_eq!(catalog.uploads[0].status, "pending");
    })
    .await
    .unwrap();
    assert_eq!(cloud.db.lock().await.entries().unwrap(), vec![saved]);
    server.abort();
}

#[tokio::test]
async fn four_independent_readers_run_while_a_fifth_waits() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(
        Store::open(dir.path()).unwrap(),
        auth::Auth::local(dir.path(), TOKEN).unwrap(),
        None,
    )
    .unwrap();
    let mut tasks = Vec::new();
    let (started, mut entered) = tokio::sync::mpsc::channel(4);
    let (release, wait) = std::sync::mpsc::channel();
    let wait = Arc::new(std::sync::Mutex::new(wait));
    for _ in 0..4 {
        let (app, started, wait) = (app.clone(), started.clone(), wait.clone());
        tasks.push(tokio::spawn(async move {
            app.read(move |r| {
                started.blocking_send(()).unwrap();
                wait.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
                r.query("SELECT count(*) FROM records")
            })
            .await
        }));
    }
    for _ in 0..4 {
        tokio::time::timeout(Duration::from_secs(5), entered.recv())
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(app.slots.available_permits(), 0);
    let fifth = app.read(|r| r.query("SELECT count(*) FROM records"));
    tokio::pin!(fifth);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(fifth.as_mut().poll(&mut context).is_pending());
    for _ in 0..4 {
        release.send(()).unwrap();
    }
    for task in tasks {
        assert_eq!(task.await.unwrap().unwrap().rows[0][0], "0");
    }
    assert_eq!(fifth.await.unwrap().rows[0][0], "0");
}
