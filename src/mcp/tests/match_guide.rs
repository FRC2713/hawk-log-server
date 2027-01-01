//! Run every query in the match guide against a small match with known answers.
use super::*;
use crate::match_fixture::{AUTO_US, MATCH_TIME_S, Play, export, write_log};

/// A full first play, its replay stopped 11 s into auto, and a newer log that was never enabled.
fn library() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let plays = [
        ("Final 2", "21-00-00", -3600, Some(20.0), "aaa", false),
        ("Final 2 (2)", "22-00-00", 1, Some(11.0), "bbb", true),
        ("Final 2 (3)", "22-30-00", 1800, None, "bbb", false),
    ];
    for (session, time, late_s, auto_end, build, dropout) in plays {
        let path = dir.path().join("log.wpilog");
        write_log(
            &path,
            &Play {
                late_s,
                auto_end,
                build,
                dropout,
                ..Play::default()
            },
        );
        db.upload(
            Upload {
                robot: "Hawk".into(),
                team: Some(2713),
                season: Some(2026),
                session: session.into(),
                filename: format!("akit_26-03-15_{time}_new_e15.wpilog"),
            },
            &std::fs::read(path).unwrap(),
        )
        .unwrap();
    }
    for (key, time, team) in [
        ("2026new_f1m2", MATCH_TIME_S, 2713),
        ("2026new_f1m1", MATCH_TIME_S - 1_700, 2713),
        ("2026new_qm1", MATCH_TIME_S - 9_000, 148),
    ] {
        let imported = db.scout_zip(&export(key, time, team, true)).unwrap();
        assert_eq!(imported[0]["status"], "imported", "{imported:?}");
    }
    let auth = Auth::local(dir.path(), TOKEN).unwrap();
    (dir, App::new(db, auth, None).unwrap().router(""))
}

async fn rows(router: &Router, sql: &str) -> Vec<Value> {
    let reply = invoke(router, "query", json!({"sql":sql})).await;
    assert_eq!(reply["data"]["complete"], true, "{sql}\n{reply}");
    reply["data"]["rows"].as_array().unwrap().clone()
}

#[tokio::test]
async fn every_match_guide_query_finds_the_known_answer() {
    let (_dir, router) = library();
    let init = rpc(&router, "initialize", json!({})).await;
    let text = init["instructions"].as_str().unwrap();
    assert!(text.starts_with("For any question about a match, read the match guide first"));

    let logs = rows(
        &router,
        "SELECT source_id, session_id, robot_id FROM sources ORDER BY filename",
    )
    .await;
    let id = |log: usize, column: usize| logs[log][column].as_str().unwrap().to_owned();
    let replay = id(1, 0);
    let guide = guide("match").unwrap().replace('\r', "");
    let queries: Vec<_> = guide
        .split("```sql\n")
        .skip(1)
        .map(|s| {
            s.split("```")
                .next()
                .unwrap()
                .replace("OLDER_LOG_ID", &id(0, 0))
                .replace("LOG_ID", &replay)
                .replace("ROBOT_ID", &id(1, 2))
                .replace("SESSION_ID", &id(1, 1))
                .replace("MATCH_KEY", "2026new_f1m2")
                .replace("TEAM_NO", "2713")
                .replace("EVENT_CODE", "2026new")
                .replace("SIGNAL_NAME", "/RealOutputs/Drive/MeasuredLinearSpeed")
        })
        .collect();
    assert_eq!(queries.len(), 4);

    let recordings = rows(&router, &queries[0]).await;
    assert_eq!(recordings[0][0], "Final 2 (3)", "newest first");
    assert_eq!(
        json!([recordings[1][5], recordings[1][6]]),
        json!(["2026new_f1m2", "linked"])
    );
    assert_eq!(
        json!([recordings[2][5], recordings[2][6], recordings[2][7]]),
        json!([null, "check", "time_differs"])
    );
    let newest = queries[1].replace(&replay, &id(2, 0));
    let enabled = rows(&router, &newest).await;
    assert!(enabled.iter().all(|r| r[0] != id(2, 0)), "never enabled");
    let periods = rows(&router, &queries[1].replace(&id(0, 0), "none")).await;
    assert_eq!(periods[0][1], "auto");
    // The log runs half a second behind the video.
    assert!((periods[0][4].as_f64().unwrap() + 0.5).abs() <= 0.1);
    assert!((periods[0][5].as_f64().unwrap() - 10.5).abs() <= 0.1);

    let seconds = rows(&router, &queries[2]).await;
    for r in &seconds[6..24] {
        assert_eq!(r[1], 0.0, "stopped: {r}");
    }
    let shots: i64 = seconds[7..10]
        .iter()
        .map(|r| r[5].as_str().unwrap().parse::<i64>().unwrap())
        .sum();
    assert_eq!(shots, 3);

    assert_eq!(rows(&router, &queries[3]).await.len(), 3);
}

#[tokio::test]
async fn field_search_returns_usable_ids_and_ranges() {
    let (dir, router) = library();
    let logs = rows(
        &router,
        "SELECT session_id, robot_id, source_id FROM sources ORDER BY filename",
    )
    .await;
    let session = &logs[1][0];
    let find = async |args: Value| invoke(&router, "find_fields", args).await;
    let found = find(json!({"session_id":session,"text":"/"})).await;
    let names: Vec<_> = found["data"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r[1].as_str().unwrap())
        .collect();
    // Changing numbers, then other values that were logged more than once, then the rest.
    assert_eq!(
        names,
        [
            "/DriverStation/MatchTime",
            "/RealOutputs/Drive/MeasuredLinearSpeed",
            "/SystemStats/EpochTimeMicros",
            "/DriverStation/Autonomous",
            "/DriverStation/Enabled",
            "/Turret/Connected",
            "/RealMetadata/GitSHA",
            "/RealOutputs/Odometry/Robot",
        ]
    );
    let one = find(json!({"session_id":session,"text":"/","limit":1})).await;
    let first = &one["data"]["rows"][0];
    assert_eq!(first[12], "8", "matches counts every signal");
    assert_eq!(first[6], 0.0);
    assert_eq!(first[7], 140.0);
    assert_eq!(first[9], logs[1][2]);

    let built = invoke(
        &router,
        "build_query",
        json!({"field_ids":[first[0]],"clock":"match"}),
    )
    .await;
    assert_eq!(built["data"]["match_key"], "2026new_f1m2", "{built}");
    assert_eq!(built["data"]["clock"], "match_time_us");
    let sql = built["data"]["sql"].as_str().unwrap();
    let timer = rows(&router, sql).await;
    // The log's first value, 20, appears up to one refresh after auto starts.
    let start: i64 = timer[0][0].as_str().unwrap().parse().unwrap();
    assert!((-200_000..700_000).contains(&start), "{start}");
    assert_eq!(timer[0][1], 20.0);

    let everywhere = find(json!({"robot":logs[1][1],"text":"turret connected"})).await;
    assert_eq!(everywhere["data"]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(everywhere["data"]["rows"][0][9], logs[2][2], "newest log");
    let both = find(json!({"robot":logs[1][1],"session_id":session,"text":"x"})).await;
    assert_eq!(both["error"]["code"], "invalid_arguments");

    let unlinked = invoke(
        &router,
        "get_match_frames",
        json!({"source_id":logs[2][2],"log_times_us":[1]}),
    )
    .await;
    assert_eq!(unlinked["error"]["code"], "unaligned");
    // A linked log reaches the video lookup, which has no file here.
    let linked = invoke(
        &router,
        "get_match_frames",
        json!({"source_id":logs[1][2],"log_times_us":[AUTO_US]}),
    )
    .await;
    assert_eq!(linked["error"]["code"], "video_not_available");

    // Outside the video, each tile still gives both clocks.
    let videos = dir.path().join("videos");
    std::fs::create_dir_all(&videos).unwrap();
    std::fs::write(videos.join("2026new_f1m2.mp4"), []).unwrap();
    std::fs::write(
        videos.join("2026new_f1m2.json"),
        r#"[{"match_start_us":0,"match_stop_us":1,"video_start_us":0}]"#,
    )
    .unwrap();
    let range = json!({"source_id":logs[1][2],"log_start_us":AUTO_US + 1_000_000,
        "log_stop_us":AUTO_US + 5_000_000,"count":2});
    let sheet = invoke(&router, "get_match_contact_sheet", range.clone()).await;
    assert_eq!(sheet["data"]["match_key"], "2026new_f1m2", "{sheet}");
    assert!(sheet["data"]["match_error_us"].is_i64());
    for (tile, log_us) in [(0, AUTO_US + 1_000_000), (1, AUTO_US + 3_000_000)] {
        let tile = &sheet["data"]["tiles"][tile];
        assert_eq!(tile["error"], "gap");
        // Converting to match time and back can round by a microsecond.
        assert!((tile["requested_log_us"].as_i64().unwrap() - log_us).abs() <= 1);
        let match_us = tile["requested_us"].as_i64().unwrap();
        assert!((match_us - (log_us - AUTO_US - 500_000)).abs() <= 100_000);
    }
    let mut both = range;
    both["match_key"] = json!("2026new_f1m2");
    let unclear = invoke(&router, "get_match_contact_sheet", both).await;
    assert_eq!(unclear["error"]["code"], "invalid_arguments");
}

#[tokio::test]
#[ignore = "requires FFmpeg on PATH"]
async fn log_times_read_the_matching_video_frames() {
    let (dir, router) = library();
    let source = &rows(&router, "SELECT source_id FROM sources ORDER BY filename").await[1][0];
    let videos = dir.path().join("videos");
    std::fs::create_dir_all(&videos).unwrap();
    let made = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
        .args(["testsrc=size=320x180:rate=30:duration=12", "-c:v", "mpeg4"])
        .arg(videos.join("2026new_f1m2.mp4"))
        .status()
        .unwrap();
    assert!(made.success());
    std::fs::write(
        videos.join("2026new_f1m2.json"),
        r#"[{"match_start_us":0,"match_stop_us":9000000,"video_start_us":2000000}]"#,
    )
    .unwrap();

    let start = AUTO_US + 1_000_000;
    let args = json!({"source_id":source,"log_times_us":[start]});
    let frames = invoke(&router, "get_match_frames", args).await;
    let args =
        json!({"source_id":source,"log_start_us":start,"log_stop_us":start + 4_000_000,"count":4});
    let sheet = invoke(&router, "get_match_contact_sheet", args).await;
    assert_eq!(frames["data"][0]["image_index"], 0, "{frames}");
    assert_eq!(sheet["data"]["image_index"], 0, "{sheet}");
    let tiles = sheet["data"]["tiles"].as_array().unwrap();
    assert_eq!(tiles.len(), 4);
    for (i, frame) in tiles.iter().enumerate().chain([(0, &frames["data"][0])]) {
        let us = |name: &str| frame[name].as_i64().unwrap_or_else(|| panic!("{frame}"));
        let log_us = start + 1_000_000 * i as i64;
        assert!((0..=50_001).contains(&(us("actual_log_us") - log_us + 1)));
        assert_eq!(us("video_time_us") - us("actual_us"), 2_000_000);
    }
}

#[tokio::test]
async fn compare_session_reports_steady_ranges_settings_and_builds() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    // The fourth log was never enabled, so its still mechanisms don't count.
    let logs = [
        ("aaa", Some(20.0), [1.0, 1.0, 20.0]),
        ("aaa", Some(20.0), [1.1, 3.0, 20.0]),
        ("aaa", Some(20.0), [1.0, 9.0, 20.0]),
        ("zzz", None, [0.1, 1.0, 99.0]),
        ("bbb", Some(20.0), [0.5, 0.2, 10.0]),
    ];
    let mut setup = String::new();
    for (i, (build, auto_end, [arm, wheel, gain])) in logs.into_iter().enumerate() {
        let path = dir.path().join("log.wpilog");
        write_log(
            &path,
            &Play {
                late_s: i as i64 * 1_000,
                auto_end,
                build,
                ..Play::default()
            },
        );
        let upload = Upload {
            robot: "Hawk".into(),
            team: Some(2713),
            season: Some(2026),
            session: format!("Q{}", i + 1),
            filename: format!("akit_26-03-15_2{i}-00-00_new_q{}.wpilog", i + 1),
        };
        let id = db
            .upload(upload, &std::fs::read(path).unwrap())
            .unwrap()
            .source_id;
        for (name, low, high) in [
            ("/Arm/Position", 0.0, arm),
            ("/Arm/RotorPosition", 0.0, arm),
            ("/Wheel/Position", 0.0, wheel),
            ("/Tuning/Arm/P", gain, gain),
            // A target that happened not to move is not a setting.
            ("/RealOutputs/Target", gain, gain),
        ] {
            setup += &format!(
                "INSERT INTO fields VALUES ('{id}{name}','{id}','{name}','double','',0,0);
                 INSERT INTO telemetry.field_stats
                 VALUES ('{id}','{id}{name}',9,0,9,9,{low},{high},0,NULL,NULL);"
            );
        }
    }
    drop(db);
    duckdb::Connection::open(dir.path().join("logs.duckdb"))
        .unwrap()
        .execute_batch(&setup)
        .unwrap();
    let db = Store::open(dir.path()).unwrap();
    let auth = Auth::local(dir.path(), TOKEN).unwrap();
    let router = App::new(db, auth, None).unwrap().router("");
    let sessions = rows(&router, "SELECT session_id FROM sessions ORDER BY session").await;
    let compare = async |i: usize| {
        let args = json!({"session_id":sessions[i][0]});
        let reply = invoke(&router, "compare_session", args).await;
        let found = reply["data"]["rows"]
            .as_array()
            .unwrap_or_else(|| panic!("{reply}"));
        found
            .iter()
            .map(|r| json!([r[0], r[2], r[4], r[5], r[6]]))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        compare(4).await,
        [
            json!(["compared_with", null, "Q3, Q2, Q1", null, "3"]),
            json!(["build", "/RealMetadata/GitSHA", "aaa", "bbb", "1"]),
            json!(["setting", "/Tuning/Arm/P", "20.0", "10.0", "1"]),
            json!(["travel", "/Arm/Position", "0.0 to 1.1", "0.0 to 0.5", "3"]),
        ]
    );
    assert_eq!(
        compare(3).await,
        [json!(["compared_with", null, null, "never enabled", "0"])]
    );
    assert_eq!(
        compare(0).await,
        [json!(["compared_with", null, null, null, "0"])]
    );
}

#[test]
fn search_finds_a_device_by_its_mechanism() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    db.upload(
        Upload {
            robot: "Hawk".into(),
            team: None,
            season: None,
            session: "Q1".into(),
            filename: "a.hoot".into(),
        },
        include_bytes!("../../../tests/fixtures/synthetic-two-double.hoot"),
    )
    .unwrap();
    drop(db);
    duckdb::Connection::open(dir.path().join("logs.duckdb"))
        .unwrap()
        .execute_batch(
            "UPDATE fields SET name='device_52_velocity';
             INSERT INTO telemetry.device_names SELECT source_id, 'device_52', 'Turret' FROM fields;
             -- The same name on another device of the robot must not match.
             INSERT INTO telemetry.device_names SELECT source_id, 'device_5', 'Hood' FROM fields",
        )
        .unwrap();
    let db = Store::open(dir.path()).unwrap();
    let reader = db.reader().unwrap();
    let session = reader
        .query("SELECT session_id, robot_id FROM sources")
        .unwrap();
    let id = session.rows[0][0].as_str().unwrap();
    for (text, found) in [("turret velocity", 1), ("turret current", 0), ("hood", 0)] {
        let sql = field_query(FieldScope::Session(id), text, 20).unwrap();
        assert_eq!(reader.query(&sql).unwrap().rows.len(), found, "{text}");
    }
    let robots = reader.query(ROBOTS).unwrap();
    assert_eq!(robots.rows[0][5], "device_5 Hood; device_52 Turret");
}

#[tokio::test]
async fn device_problems_shows_what_was_checked() {
    let (_dir, router) = library();
    let session = rows(
        &router,
        "SELECT session_id, source_id FROM sources ORDER BY filename",
    )
    .await;
    let found = async |i: usize| {
        let args = json!({"session_id":session[i][0]});
        let reply = invoke(&router, "device_problems", args).await;
        reply["data"]["rows"].as_array().unwrap().clone()
    };
    let (clean, dropout) = (found(0).await, found(1).await);
    assert_eq!(clean.len(), 1, "{clean:?}");
    assert_eq!(json!([clean[0][0], clean[0][4]]), json!(["checked", "1"]));
    assert_eq!(dropout.len(), 2, "{dropout:?}");
    assert_eq!(dropout[0][16], session[1][1]);
    let row = &dropout[1];
    assert_eq!(
        json!([row[0], row[2], row[7], row[9]]),
        json!(["disconnected", "/Turret/Connected", 1.0, 1.0])
    );
    // The log runs half a second behind the video.
    assert!((row[11].as_f64().unwrap() - 29.5).abs() <= 0.1, "{row}");
    let unknown = invoke(&router, "device_problems", json!({"session_id":"Q1"})).await;
    assert_eq!(unknown["error"]["code"], "not_found");
}

#[tokio::test]
async fn struct_recipe_reads_every_double() {
    let (_dir, router) = library();
    let found = rows(
        &router,
        "SELECT source_id, field_id FROM fields WHERE declared_type='struct:Pose2d' LIMIT 1",
    )
    .await;
    let recipe = guide("recipes").unwrap().replace('\r', "");
    let sql = recipe
        .split("## Read a long struct array")
        .nth(1)
        .unwrap()
        .split("```sql\n")
        .nth(1)
        .unwrap()
        .split("```")
        .next()
        .unwrap()
        .replace("SOURCE", found[0][0].as_str().unwrap())
        .replace("FIELD", found[0][1].as_str().unwrap())
        .replace("START_US", "0")
        .replace("STOP_US", "200000000");
    let values: Vec<_> = rows(&router, &sql)
        .await
        .iter()
        .map(|r| (r[1].clone(), r[2].clone()))
        .collect();
    assert_eq!(
        values,
        [
            (json!("0"), json!(4.37)),
            (json!("1"), json!(0.47)),
            (json!("2"), json!(1.57))
        ]
    );
}

#[tokio::test]
async fn matches_catalog_accepts_a_robot_with_a_team() {
    let (dir, _) = library();
    let mut db = Store::open(dir.path()).unwrap();
    db.upload(
        Upload {
            robot: "No team".into(),
            team: None,
            season: None,
            session: "Practice".into(),
            filename: "a.hoot".into(),
        },
        include_bytes!("../../../tests/fixtures/synthetic-two-double.hoot"),
    )
    .unwrap();
    let auth = Auth::local(dir.path(), TOKEN).unwrap();
    let router = App::new(db, auth, None).unwrap().router("");
    let robots = rows(&router, "SELECT robot_id FROM robots ORDER BY robot").await;
    let matches = async |robot: Value| {
        invoke(
            &router,
            "catalog",
            json!({"kind":"matches","robot":robot[0]}),
        )
        .await
    };
    let listed = matches(robots[0].clone()).await;
    let keys: Vec<_> = listed["data"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r[0].clone())
        .collect();
    assert_eq!(keys, ["2026new_f1m1", "2026new_f1m2"]);
    let all = invoke(&router, "catalog", json!({"kind":"matches"})).await;
    assert_eq!(all["data"]["rows"].as_array().unwrap().len(), 3);
    let teamless = matches(robots[1].clone()).await;
    let message = teamless["error"]["message"].as_str().unwrap();
    assert!(message.contains("no team number"), "{message}");
}

#[tokio::test]
async fn wrong_ids_and_kinds_say_what_to_use() {
    let (_dir, router) = library();
    for (tool, args, expected) in [
        (
            "catalog",
            json!({"kind":"sources","robot":"2713"}),
            "robot_id from list_robots",
        ),
        (
            "find_fields",
            json!({"robot":"2713","text":"x"}),
            "No robot has ID '2713'",
        ),
        (
            "search_sessions",
            json!({"robot":"2713","text":"x"}),
            "No robot has ID '2713'",
        ),
        (
            "knowledge_search",
            json!({"robot":"2713"}),
            "No robot has ID '2713'",
        ),
        (
            "discover",
            json!({"session_id":"2713"}),
            "No session has ID '2713'",
        ),
        (
            "build_query",
            json!({"field_ids":["/Turret"]}),
            "No field has ID '/Turret'",
        ),
        ("catalog", json!({"kind":"match"}), "`matches`"),
        ("read_guide", json!({"topic":"video"}), "match, scouting"),
        (
            "query",
            json!({"sql":"SELECT {'a':1} AS pair"}),
            "pair is STRUCT",
        ),
    ] {
        let reply = invoke(&router, tool, args).await;
        let message = reply["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(expected), "{tool}: {reply}");
    }
    let sources = invoke(&router, "query", json!({"sql":"SELECT * FROM sources"})).await;
    assert_eq!(sources["ok"], true, "{sources}");
}

#[tokio::test]
async fn session_search_returns_each_session_once() {
    let (dir, router) = server();
    let path = dir.path().join("paired.wpilog");
    crate::fixture::metadata_fixture(
        &path,
        &[("/FMSInfo/MatchNumber", "int64", 7i64.to_le_bytes().to_vec())],
    );
    let upload = Request::post(
        "/api/logs?robot=Test&team=2713&season=2026&session=Coach's%20test&filename=p.wpilog",
    )
    .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
    .body(Body::from(std::fs::read(path).unwrap()))
    .unwrap();
    assert_eq!(
        router.clone().oneshot(upload).await.unwrap().status(),
        StatusCode::OK
    );
    let found = invoke(&router, "search_sessions", json!({"text":"coach"})).await;
    let found = found["data"]["rows"].as_array().unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0][5], "7");
}
