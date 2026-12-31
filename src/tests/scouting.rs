use super::*;
use serde_json::Value;
use std::io::{Cursor, Write};

fn export() -> (Value, Value) {
    let meta = json!({"id":"2026new_qm33","exported_at":"2026-12-24T04:07:51+00:00","frames":4,"fps":10.0,"events":{"match_start":1},
        "tables":{"scouting_summary":[{"slot":"B1","team":2713,"total_fuel_est":126,"total_fuel_low":101,"total_fuel_high":163},{"slot":"B2","team":123,"withheld":true}]},
        "extra":{"example":23}});
    let frames = json!({"id":"2026new_qm33","frames":4,"fps":10.0,"tracks_f0":1,
        "tracks":{"B1":{"x":[1,2,3],"y":[3,4,5],"status":"dcc","id_ok":"100"}},
        "launches":{"fields":["launch_frame","slot","target"],"rows":[[2,"B1","own_hub"],[2,"B1","own_hub"]]}});
    (meta, frames)
}

fn archive(files: &[(&str, &Value)]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for &(name, value) in files {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(value.to_string().as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[test]
fn scouting_search_respects_session_corrections_and_explicit_match_labels() {
    let root = tempfile::tempdir().unwrap();
    let mut db = Store::open(root.path()).unwrap();
    let path = root.path().join("test.wpilog");
    for (filename, label) in [
        ("MAREA_Q5.hoot", "Original"),
        ("unknown.wpilog", "2026new_sf2m1"),
        ("unlabeled.wpilog", "2026new_f1m2"),
    ] {
        let mut upload = info(filename);
        upload.session = label.into();
        if filename.ends_with(".hoot") {
            db.upload(upload, HOOT).unwrap();
        } else {
            fixture::metadata_fixture(&path, &[("/value", "string", label.as_bytes().to_vec())]);
            db.upload(upload, &fs::read(&path).unwrap()).unwrap();
        }
    }
    let mut entry = db
        .entries()
        .unwrap()
        .into_iter()
        .find(|e| e.filename.ends_with(".hoot"))
        .unwrap();
    let before = entry.metadata.clone();
    entry.metadata.event_code = Some("2026mabos".into());
    entry.metadata.match_number = Some(22);
    db.edit(entry, &before).unwrap();
    let missing = db.reader().unwrap().missing_scouting().unwrap();
    assert_eq!(
        json!(missing.keys),
        json!(["2026mabos_qm22", "2026new_f1m2", "2026new_sf2m1"])
    );
}

#[test]
fn scouting_search_covers_the_library_once_and_preserves_concurrent_imports() {
    use crate::core::store::scouting::{Pair, Pull};
    let root = tempfile::tempdir().unwrap();
    let mut db = Store::open(root.path()).unwrap();
    let reader = db.reader().unwrap();
    let path = root.path().join("test.wpilog");
    fixture::metadata_fixture(
        &path,
        &[
            ("/FMSInfo/EventName", "string", b"NEW".to_vec()),
            ("/FMSInfo/MatchType", "int64", 2_i64.to_le_bytes().to_vec()),
            (
                "/FMSInfo/MatchNumber",
                "int64",
                33_i64.to_le_bytes().to_vec(),
            ),
        ],
    );
    db.upload(info("recorded.wpilog"), &fs::read(&path).unwrap())
        .unwrap();
    for name in ["NEW_Q033.wpilog", "NEW_P1.wpilog", "practice.wpilog"] {
        fixture::metadata_fixture(&path, &[("/value", "string", name.as_bytes().to_vec())]);
        let mut upload = info(name);
        upload.session = name.to_owned();
        db.upload(upload, &fs::read(&path).unwrap()).unwrap();
    }
    let missing = reader.missing_scouting().unwrap();
    assert_eq!(json!(missing.keys), json!(["2026new_qm33"]));
    let (mut meta, frames) = export();
    let original = db
        .scout_zip(&archive(&[("meta.json", &meta), ("frames.json", &frames)]))
        .unwrap();
    let search = reader.missing_scouting().unwrap().search().unwrap();
    assert_eq!(
        search,
        json!({"available":[],"unavailable":[],"covered":1,"unidentified_sessions":2})
    );

    let pull: Pull = serde_json::from_value(json!({
        "provider":"frcscout","match_key":"2026new_qm33","only_missing":true
    }))
    .unwrap();
    meta["exported_at"] = json!("2026-12-25T04:07:51+00:00");
    let result = pull
        .import(&mut db, Pair::new(meta.to_string(), frames.to_string()))
        .unwrap();
    assert_eq!(result["status"], "unchanged");
    assert_eq!(result["sha256"], original[0]["sha256"]);
}

#[test]
fn scouting_zip_rejects_duplicate_paths_before_import() {
    let root = tempfile::tempdir().unwrap();
    let mut db = Store::open(root.path()).unwrap();
    let (meta, frames) = export();
    let mut other = meta.clone();
    other["tables"]["scouting_summary"][0]["team"] = json!(456);
    for (name, value) in [("other/meta.json", &other), ("other/frames.json", &frames)] {
        let mut bytes = archive(&[
            ("match/meta.json", &meta),
            ("match/frames.json", &frames),
            (name, value),
        ]);
        // ZipWriter refuses duplicates. Rename the local and central directory entries.
        for _ in 0..2 {
            let at = bytes
                .windows(name.len())
                .position(|w| w == name.as_bytes())
                .unwrap();
            bytes[at..at + 5].copy_from_slice(b"match");
        }
        assert_eq!(db.scout_zip(&bytes).unwrap_err().code, "invalid_scouting");
    }
    let catalog = db.reader().unwrap().catalog(None).unwrap();
    assert!(catalog.scouting.is_empty());
}

#[test]
fn scouting_rejects_malformed_launches_without_replacing_active_events() {
    let root = tempfile::tempdir().unwrap();
    let mut db = Store::open(root.path()).unwrap();
    let (mut meta, mut frames) = export();
    let reader = db.reader().unwrap();
    let mut import = |m: &Value, f: &Value| {
        db.scout_zip(&archive(&[("meta.json", m), ("frames.json", f)]))
            .unwrap()
            .remove(0)
    };
    let original = import(&meta, &frames);
    assert_eq!(original["status"], "imported");
    meta["exported_at"] = json!("2026-12-25T04:07:51+00:00");
    for malformed in [
        json!(null),
        json!({"fields":["launch_frame"]}),
        json!({"fields":["launch_frame"],"rows":null}),
        json!({"fields":["launch_frame"],"rows":{}}),
    ] {
        frames["launches"] = malformed;
        assert_eq!(import(&meta, &frames)["status"], "failed");
    }
    let catalog = reader.catalog(None).unwrap();
    assert_eq!(catalog.revision, 1);
    assert_eq!(catalog.scouting[0]["sha256"], original["sha256"]);
    let events = || reader.query("SELECT team FROM scout_events").unwrap().rows;
    assert_eq!(json!(events()), json!([[2713], [2713]]));
    frames["launches"] = json!({"fields":["launch_frame"],"rows":[]});
    assert_eq!(import(&meta, &frames)["active"], true);
    assert!(events().is_empty());
}

#[tokio::test]
async fn scouting_import_routes_and_queries() {
    use tower::ServiceExt;
    let root = tempfile::tempdir().unwrap();
    let app = App::new(
        Store::open(root.path()).unwrap(),
        auth::Auth::local(root.path(), TOKEN).unwrap(),
        None,
    )
    .unwrap();
    let router = app.clone().router("");
    let post = |path: &'static str, kind: &'static str, body: Vec<u8>| {
        let router = router.clone();
        async move {
            let response = router
                .oneshot(
                    Request::post(path)
                        .header("authorization", AUTH)
                        .header("content-type", kind)
                        .body(axum::body::Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let data = to_bytes(response.into_body(), 65536).await.unwrap();
            (
                status,
                serde_json::from_slice::<serde_json::Value>(&data)
                    .unwrap_or_else(|_| json!(String::from_utf8_lossy(&data))),
            )
        }
    };
    let (meta, frames) = export();
    let (status, missing) = post("/api/scouting/missing", "", vec![]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        missing,
        json!({"available":[],"unavailable":[],"covered":0,"unidentified_sessions":0})
    );
    let bytes = archive(&[
        ("match/meta.json", &meta),
        ("match/frames.json", &frames),
        ("bad/meta.json", &meta),
    ]);
    for expected in ["imported", "unchanged"] {
        let (status, rows) = post(
            "/api/logs?filename=test.zip",
            "application/zip",
            bytes.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{rows}");
        assert_eq!(rows[0]["status"], "failed");
        assert_eq!(rows[1]["status"], expected, "{rows}");
    }
    let (_, catalog) = post("/api/catalog", "", vec![]).await;
    assert_eq!(catalog["scouting"][0]["match_key"], "2026new_qm33");
    let hash = &catalog["scouting"][0]["sha256"];
    let (_, videos) = post("/api/videos/missing", "", vec![]).await;
    assert_eq!(videos["available"], json!(["2026new_qm33"]));
    let (status, _) = post(
        "/api/videos/pull",
        "application/json",
        br#"{"match_key":"2026new_qm33"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!root.path().join("videos").exists());
    let (_, result) = post(
        "/api/reprocess",
        "application/json",
        json!({"sha256":hash}).to_string().into_bytes(),
    )
    .await;
    assert_eq!(result["status"], "reprocessed", "{result}");
    let (_, q) = post(
        "/api/query",
        "text/plain",
        b"SELECT team,match_time_us FROM scout_events WHERE target='own_hub'".to_vec(),
    )
    .await;
    assert_eq!(
        q["rows"],
        json!([[2713, "100000"], [2713, "100000"]]),
        "{q}"
    );
    let (_, q) = post(
        "/api/query",
        "text/plain",
        b"SELECT json_extract_string(meta_json,'$.extra.example') FROM scouting_exports".to_vec(),
    )
    .await;
    assert_eq!(q["rows"], json!([["23"]]), "{q}");
    let (_, q) = post(
        "/api/query",
        "text/plain",
        b"SELECT x_m,id_ok FROM scout_tracks ORDER BY analysis_frame".to_vec(),
    )
    .await;
    assert_eq!(
        q["rows"],
        json!([[1.0, true], [2.0, false], [3.0, false]]),
        "{q}"
    );
    let (status, _) = post(
        "/api/logs",
        "application/json",
        br#"{"provider":"frcscout","match_key":"../bad"}"#.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let backup = root.path().join("backup");
    app.db.lock().await.backup(&backup).unwrap();
    let restored = root.path().join("restored");
    Store::restore(&backup, &restored).unwrap();
    let db = Store::open(&restored).unwrap();
    assert_eq!(
        json!(
            db.reader()
                .unwrap()
                .query("SELECT team, fuel_est FROM scout_teams ORDER BY slot")
                .unwrap()
                .rows
        ),
        json!([[2713, 126.0], [123, null]])
    );
}
