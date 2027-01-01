use super::*;
use crate::auth::Auth;
use crate::core::store::{Store, Upload};
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use tower::ServiceExt;

const TOKEN: &str = "native-test-token";

fn server() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    add_log(&mut db);
    let auth = Auth::local(dir.path(), TOKEN).unwrap();
    (dir, App::new(db, auth, None).unwrap().router(""))
}

fn add_log(db: &mut Store) {
    db.upload(
        Upload {
            robot: "Test".into(),
            team: Some(2713),
            season: Some(2026),
            session: "Coach's test".into(),
            filename: "TXFOR_Q1.hoot".into(),
        },
        include_bytes!("../../tests/fixtures/synthetic-two-double.hoot"),
    )
    .unwrap();
}

#[tokio::test]
async fn scouting_frames_require_registered_media_and_covered_times() {
    let (dir, router) = server();
    let matches = invoke(&router, "catalog", json!({"kind":"matches"})).await;
    assert_eq!(matches["data"]["rows"], json!([]));
    let args = json!({"match_key":"2026new_qm33","match_times_us":[100]});
    let unavailable = invoke(&router, "get_match_frames", args.clone()).await;
    assert_eq!(unavailable["error"]["code"], "video_not_available");
    let bad = invoke(
        &router,
        "get_match_frames",
        json!({"match_key":"../2026new_qm33","match_times_us":[100]}),
    )
    .await;
    assert_eq!(bad["error"]["code"], "invalid_arguments");
    let videos = dir.path().join("videos");
    std::fs::create_dir_all(&videos).unwrap();
    std::fs::write(videos.join("2026new_qm33.mp4"), []).unwrap();
    let pull = json!({"match_key":"2026new_qm33"});
    let partial = invoke(&router, "pull_match_video", pull.clone()).await;
    assert_eq!(partial["error"]["code"], "incomplete_video");
    let invalid = invoke(
        &router,
        "pull_match_video",
        json!({"match_key":"../2026new_qm33"}),
    )
    .await;
    assert_eq!(invalid["error"]["code"], "invalid_arguments");
    std::fs::write(
        videos.join("2026new_qm33.json"),
        r#"[{"match_start_us":0,"match_stop_us":100,"video_start_us":42}]"#,
    )
    .unwrap();
    let existing = invoke(&router, "pull_match_video", pull).await;
    assert_eq!(existing["data"]["status"], "unchanged");
    let result = invoke(&router, "get_match_frames", args).await;
    assert_eq!(result["data"][0]["error"], "gap");
    let range =
        json!({"match_key":"2026new_qm33","match_start_us":100,"match_stop_us":300,"count":2});
    let sheet = invoke(&router, "get_match_contact_sheet", range).await;
    assert_eq!(
        sheet["data"]["tiles"],
        json!([
            {"tile":0,"requested_us":100,"error":"gap"},
            {"tile":1,"requested_us":200,"error":"gap"}
        ])
    );
    assert!(sheet["data"].get("image_index").is_none());
}

#[tokio::test]
async fn match_catalog_lists_video_ranges_with_and_without_an_export() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    add_log(&mut db);
    for (key, team) in [("2026new_qm1", 148), ("2026new_qm33", 2713)] {
        let meta = json!({"id":key,"exported_at":"2026-12-24T04:07:51+00:00","frames":4,"fps":10.0,
            "events":{"match_start":1},"tables":{"scouting_summary":[{"slot":"B1","team":team}]}});
        let frames = json!({"id":key,"frames":4,"fps":10.0,"tracks_f0":1,"tracks":{},
            "launches":{"fields":["launch_frame","slot","target"],"rows":[]}});
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, value) in [("meta.json", meta), ("frames.json", frames)] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut zip, value.to_string().as_bytes()).unwrap();
        }
        let imported = db.scout_zip(&zip.finish().unwrap().into_inner()).unwrap();
        assert_eq!(imported[0]["status"], "imported", "{imported:?}");
    }
    let videos = dir.path().join("videos");
    std::fs::create_dir_all(&videos).unwrap();
    let span = r#"[{"match_start_us":0,"match_stop_us":100,"video_start_us":42},
        {"match_start_us":200,"match_stop_us":300,"video_start_us":242}]"#;
    for (key, timing) in [
        ("2026new_qm33", span),
        ("2026new_qm2", span),
        ("2026new_qm3", "[]"),
    ] {
        std::fs::write(videos.join(key).with_extension("mp4"), []).unwrap();
        std::fs::write(videos.join(key).with_extension("json"), timing).unwrap();
    }
    // A timing file without a recording is not usable video.
    std::fs::write(videos.join("2026new_qm4.json"), span).unwrap();
    let auth = Auth::local(dir.path(), TOKEN).unwrap();
    let router = App::new(db, auth, None).unwrap().router("");
    let matches = invoke(&router, "catalog", json!({"kind":"matches"})).await;
    assert_eq!(matches["data"]["columns"][3]["name"], "video_ranges_us");
    let rows = matches["data"]["rows"].as_array().unwrap();
    let listed: Vec<_> = rows
        .iter()
        .map(|r| json!([r[0], r[1].is_string(), r[3]]))
        .collect();
    assert_eq!(
        json!(listed),
        json!([
            ["2026new_qm1", true, null],
            ["2026new_qm2", false, [[0, 100], [200, 300]]],
            ["2026new_qm33", true, [[0, 100], [200, 300]]]
        ])
    );
    // Only exports say who played, so a robot's list leaves out video without one.
    let robots = invoke(&router, "list_robots", json!({})).await;
    let args = json!({"kind":"matches","robot":robots["data"]["rows"][0][0]});
    let played = invoke(&router, "catalog", args).await;
    assert_eq!(played["data"]["columns"][3]["name"], "video_ranges_us");
    let rows = played["data"]["rows"].as_array().unwrap();
    let listed: Vec<_> = rows.iter().map(|r| json!([r[0], r[3]])).collect();
    assert_eq!(
        json!(listed),
        json!([["2026new_qm33", [[0, 100], [200, 300]]]])
    );
}

#[tokio::test]
async fn video_frames_do_not_use_query_slots() {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    let auth = Auth::local(dir.path(), TOKEN).unwrap();
    let app = App::new(db, auth, None).unwrap();
    let slots = app.slots.available_permits() as u32;
    let _queries = app.slots.clone().try_acquire_many_owned(slots).unwrap();
    let args = json!({"match_key":"2026new_qm33","match_times_us":[100]});
    let result = invoke(&app.router(""), "get_match_frames", args).await;
    assert_eq!(result["error"]["code"], "video_not_available");
}

mod match_guide;

async fn rpc(router: &Router, method: &str, params: Value) -> Value {
    let request = json!({"jsonrpc":"2.0","id":"check","method":method,"params":params});
    let response = router
        .clone()
        .oneshot(
            Request::post("/mcp")
                .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(request.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    // Room for the largest picture reply, which is base64.
    let body = to_bytes(response.into_body(), 5_000_000).await.unwrap();
    let reply: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(reply["id"], "check");
    assert!(reply["result"].is_object(), "{reply}");
    reply["result"].clone()
}

async fn invoke(router: &Router, name: &str, args: Value) -> Value {
    let result = rpc(router, "tools/call", json!({"name":name,"arguments":args})).await;
    let envelope: Value =
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["isError"], envelope["ok"] == false);
    envelope
}

#[tokio::test]
async fn transport_requires_auth_and_exposes_guides() {
    let (_dir, router) = server();
    let post = || Request::post("/mcp").header(header::CONTENT_TYPE, "application/json");
    let denied = router
        .clone()
        .oneshot(post().body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let foreign = router
        .clone()
        .oneshot(
            post()
                .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                .header(header::HOST, "localhost")
                .header(header::ORIGIN, "https://other.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);

    let init = rpc(
        &router,
        "initialize",
        json!({"protocolVersion":"2025-06-18"}),
    )
    .await;
    assert_eq!(init["protocolVersion"], "2025-06-18");
    assert_eq!(init["serverInfo"]["name"], "hawk-log-server");
    assert_eq!(init["serverInfo"]["title"], "Hawk Log Server");
    let listed = rpc(&router, "tools/list", json!({})).await;
    let tools = listed["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 18);
    assert!(tools.iter().any(|t| t["name"] == "pull_match_video"));
    assert!(tools.iter().any(|t| t["name"] == "get_match_frames"));
    assert!(tools.iter().any(|t| t["name"] == "get_match_contact_sheet"));
    for t in tools {
        assert_eq!(
            t["annotations"]["readOnlyHint"],
            !["knowledge_save", "pull_match_video", "submit_feedback"]
                .contains(&t["name"].as_str().unwrap())
        );
        assert_eq!(
            t["annotations"]["openWorldHint"],
            t["name"] == "pull_match_video"
        );
    }
    let resources = rpc(&router, "resources/list", json!({})).await;
    let resources = resources["resources"].as_array().unwrap();
    assert!(!resources.is_empty());
    for resource in resources {
        assert_eq!(
            resource["uri"],
            format!(
                "hawk-log-server://guide/{}",
                resource["name"].as_str().unwrap()
            )
        );
        let read = rpc(&router, "resources/read", json!({"uri":resource["uri"]})).await;
        let tool = rpc(
            &router,
            "tools/call",
            json!({"name":"read_guide","arguments":{"topic":resource["name"]}}),
        )
        .await;
        assert_eq!(tool["content"][0]["text"], read["contents"][0]["text"]);
    }
    let refused = invoke(&router, "query", json!({"sql":"DELETE FROM robots"})).await;
    assert_eq!(refused["error"]["code"], "read_only_violation");
    let refused = invoke(
        &router,
        "preview_alignment",
        json!({"sha256":"a","reference_sha256":"b","expected":{}}),
    )
    .await;
    assert_eq!(refused["error"]["code"], "invalid_arguments");
}

#[tokio::test]
async fn discovery_and_queries_use_native_catalog() {
    let (_dir, router) = server();
    let robots = invoke(&router, "list_robots", json!({})).await;
    let robot = &robots["data"]["rows"][0][0];
    assert_eq!(robots["data"]["rows"][0][1], "Test", "{robots}");
    let sessions = invoke(&router, "search_sessions", json!({"text":""})).await;
    let session = &sessions["data"]["rows"][0][1];
    let discovery = invoke(&router, "discover", json!({"session_id":session})).await;
    let source = discovery["data"]["rows"][0][4].as_str().unwrap();
    assert_eq!(discovery["data"]["rows"][0][10], "2026txfor");
    assert_eq!(discovery["data"]["rows"][0][11], "Simulation");
    let by_event = invoke(&router, "search_sessions", json!({"text":"2026TXFOR"})).await;
    assert_eq!(by_event["data"]["rows"][0][2], "Coach's test");
    let fields = invoke(&router, "find_fields", json!({"robot":robot,"text":"X"})).await;
    assert_eq!(fields["data"]["rows"][0][1], "x", "{fields}");
    let summary = invoke(
        &router,
        "query",
        json!({"sql": "SELECT event_code, finite_count, min_value, max_value FROM signal_summaries WHERE name='x'"}),
    )
    .await;
    assert_eq!(
        summary["data"]["rows"],
        json!([["2026txfor", "2", 1.0, 2.0]])
    );
    for kind in ["robots", "sessions", "sources", "alignments"] {
        let catalog = invoke(&router, "catalog", json!({"kind":kind,"robot":robot})).await;
        assert!(catalog["data"]["rows"][0].is_array(), "{kind}: {catalog}");
    }
    let guide = guide("recipes").unwrap().replace('\r', "");
    let mut queries = guide.split("```sql\n").skip(1).map(|s| {
        s.split("```")
            .next()
            .unwrap()
            .replace("SOURCE", source)
            .replace("OFFSET_US", "0")
            .replace("START_US", "0")
            .replace("STOP_US", "100000000")
    });
    let declarations = invoke(&router, "query", json!({"sql":queries.next().unwrap()})).await;
    let field = declarations["data"]["rows"][0][0].as_str().unwrap();
    let mut results = Vec::new();
    for sql in queries.by_ref().take(7) {
        let data = invoke(&router, "query", json!({"sql":sql.replace("FIELD",field)})).await;
        assert_eq!(data["data"]["complete"], true, "{data}");
        results.push(data["data"]["rows"].clone());
    }
    assert_eq!(results.len(), 7);
    assert_eq!(results[0][0][3], 1.0);
    assert_eq!(results[0][1][3], 2.0);
    assert_eq!(results[1], json!([]));
    assert_eq!(results[2][0][0], 0.0);
    assert_eq!(results[3][0][1], 1.0);
    assert_eq!(results[3][1][1], 2.0);
    assert_eq!(results[4], json!([]));
    assert_eq!(results[5], json!([]));
    assert_eq!(results[6], json!([["TXFOR_Q1.hoot", source, false]]));
    let summary = queries.next().unwrap();
    assert!(queries.next().is_none());

    let path = _dir.path().join("power.wpilog");
    crate::fixture::metadata_fixture(
        &path,
        &[
            ("Voltage", "double", 12f64.to_le_bytes().to_vec()),
            ("Current", "double", 3f64.to_le_bytes().to_vec()),
        ],
    );
    let upload = Request::post("/api/logs?robot=Test&filename=power.wpilog")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .body(Body::from(std::fs::read(path).unwrap()))
        .unwrap();
    assert_eq!(
        router.clone().oneshot(upload).await.unwrap().status(),
        StatusCode::OK
    );
    let ids = invoke(&router,"query",json!({"sql":"SELECT field_id FROM fields WHERE name IN ('Current','Voltage') ORDER BY name"})).await;
    let rows = &ids["data"]["rows"];
    let recipe = guide
        .split("```json\n")
        .nth(1)
        .unwrap()
        .split("```")
        .next()
        .unwrap()
        .replace("CURRENT_ID", rows[0][0].as_str().unwrap())
        .replace("VOLTAGE_ID", rows[1][0].as_str().unwrap());
    let built = invoke(
        &router,
        "build_query",
        serde_json::from_str(&recipe).unwrap(),
    )
    .await;
    assert_eq!(built["data"]["clock"], "source_time_us", "{built}");
    assert_eq!(
        built["data"]["columns"],
        json!([
            {"name":"Current","declared_type":"double","unit":null},
            {"name":"Voltage","declared_type":"double","unit":null}
        ])
    );
    let sql = built["data"]["sql"].as_str().unwrap();
    let preview = invoke(&router, "query", json!({"sql":sql})).await;
    assert_eq!(
        preview["data"]["rows"],
        json!([["10", 3.0, 12.0]]),
        "{preview}"
    );
    let prefix = sql.split_once("SELECT * FROM readings").unwrap().0;
    let result = invoke(
        &router,
        "query",
        json!({"sql":format!("{prefix}{summary}")}),
    )
    .await;
    assert_eq!(
        result["data"]["rows"],
        json!([["1", "1", 36.0]]),
        "{result}"
    );
    let mixed = invoke(
        &router,
        "build_query",
        json!({"field_ids":[field,rows[0][0]]}),
    )
    .await;
    assert_eq!(mixed["error"]["code"], "invalid_arguments");
}

#[tokio::test]
async fn feedback_is_saved_during_an_import_and_read_by_the_cli() {
    use clap::Parser;
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    let auth = Auth::local(dir.path(), TOKEN).unwrap();
    let app = App::new(db, auth, None).unwrap();
    let _import = app.db.clone().try_lock_owned().unwrap();
    let router = app.router("");
    let report = json!({"kind":"bug","title":"Query fails","body":"SELECT 1","tool":"query"});
    let saved = invoke(&router, "submit_feedback", report.clone()).await;
    assert_eq!(saved["data"]["saved"], true, "{saved}");
    let again = invoke(&router, "submit_feedback", report).await;
    assert_eq!(again["data"]["id"], saved["data"]["id"]);
    for bad in [
        json!({"kind":"praise","title":"Title","body":"Body"}),
        json!({"kind":"bug","title":"Title"}),
        json!({"kind":"bug","title":"Title","body":"Body","severity":"high"}),
    ] {
        let refused = invoke(&router, "submit_feedback", bad).await;
        assert_eq!(refused["error"]["code"], "invalid_arguments");
    }

    let cli = |data: &std::path::Path| {
        crate::Options::try_parse_from([
            "hawk-log-server",
            "--data",
            data.to_str().unwrap(),
            "feedback",
        ])
        .unwrap()
        .run_command()
    };
    let printed: Value = serde_json::from_str(&cli(dir.path()).unwrap().unwrap()).unwrap();
    assert_eq!(printed.as_array().unwrap().len(), 1, "{printed}");
    assert_eq!(printed[0]["id"], saved["data"]["id"]);
    assert_eq!(printed[0]["kind"], "bug");
    assert_eq!(printed[0]["body"], "SELECT 1");
    let missing = cli(&dir.path().join("typo")).unwrap_err();
    assert_eq!(missing.code, "invalid_directory");
}

#[tokio::test]
async fn session_knowledge_requires_matching_previous_text() {
    let (_dir, router) = server();
    let sessions = invoke(&router, "search_sessions", json!({"text":"COACH'S"})).await;
    let id = &sessions["data"]["rows"][0][1];
    assert_eq!(sessions["data"]["rows"][0][2], "Coach's test", "{sessions}");
    let save = json!({"session_id":id,"expected":"","body":"Wheel changed"});
    let saved = invoke(&router, "knowledge_save", save.clone()).await;
    assert_eq!(saved["data"]["saved"], true, "{saved}");
    let stale = invoke(&router, "knowledge_save", save).await;
    assert_eq!(stale["error"]["code"], "assignment_conflict");
    let search = invoke(
        &router,
        "knowledge_search",
        json!({"season":2026,"text":"wheel"}),
    )
    .await;
    assert_eq!(search["data"]["rows"][0][2], *id, "{search}");
    let current = invoke(&router, "knowledge_get", json!({"session_id":id})).await;
    assert_eq!(current["data"]["rows"][0][1], "Wheel changed");

    let robot = &sessions["data"]["rows"][0][0];
    let save = json!({"robot":robot,"expected":"","body":"Wheel radius is 2 in."});
    let saved = invoke(&router, "knowledge_save", save).await;
    assert_eq!(saved["data"]["saved"], true, "{saved}");
    let found = invoke(&router, "knowledge_search", json!({"text":"wheel"})).await;
    let rows = found["data"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{found}");
    assert_eq!(json!([rows[0][0], rows[0][2]]), json!([robot, null]));
    let notes = invoke(&router, "knowledge_get", json!({"robot":robot})).await;
    assert_eq!(notes["data"]["rows"][0][1], "Wheel radius is 2 in.");
    let listed = invoke(&router, "list_robots", json!({})).await;
    assert_eq!(listed["data"]["rows"][0][4], "Wheel radius is 2 in.");
    let both = json!({"session_id":id,"robot":robot});
    let unclear = invoke(&router, "knowledge_get", both).await;
    assert_eq!(unclear["error"]["code"], "invalid_arguments");
}

#[test]
fn field_search_ranks_direct_matches_and_scopes_synonyms_by_robot() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let path = dir.path().join("synonyms.wpilog");
    for (robot, names) in [
        (
            "Alpha",
            vec![
                "FlywheelVelocityRPS",
                "ShooterSpeed",
                "ElevatorTemp",
                "Warm",
            ],
        ),
        ("Beta", vec!["LauncherRPM"]),
    ] {
        let fields = names
            .iter()
            .map(|name| (*name, "double", 12f64.to_le_bytes().to_vec()))
            .collect::<Vec<_>>();
        crate::fixture::metadata_fixture(&path, &fields);
        db.upload(
            Upload {
                robot: robot.into(),
                team: None,
                season: None,
                session: "Q1".into(),
                filename: "synonyms.wpilog".into(),
            },
            &std::fs::read(&path).unwrap(),
        )
        .unwrap();
    }
    let r = db.reader().unwrap();
    let robot = r
        .query("SELECT robot_id FROM robots WHERE robot='Alpha'")
        .unwrap()
        .rows[0][0]
        .as_str()
        .unwrap()
        .to_owned();
    let search = |text| {
        r.query(&field_query(FieldScope::Robot(&robot), text, 20).unwrap())
            .unwrap()
            .rows
    };
    let rows = search("SHOOTER speed");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][1], "ShooterSpeed");
    assert_eq!(rows[1][1], "FlywheelVelocityRPS");
    assert_eq!(search("lift temperature")[0][1], "ElevatorTemp");
    assert_eq!(search("wheelVel")[0][1], "FlywheelVelocityRPS");
    assert!(search("pivot").is_empty());
    assert!(search("shooter height").is_empty());
    assert!(search("x'").is_empty());
}
