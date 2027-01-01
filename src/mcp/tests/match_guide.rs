//! Run every query in the match guide against a small match with known answers.
use super::*;
use std::{io::Write, path::Path};

#[path = "../../../tests/common/interpretation_fixture.rs"]
mod interpretation_fixture;

const MATCH_TIME_S: i64 = 1_773_613_932;
const AUTO_US: i64 = 100_000_000;
const S: f64 = 1e6;

/// Speed in match seconds: uneven driving, stopped from 6 s until teleop.
fn speed(t: f64) -> f64 {
    if (0.0..6.0).contains(&t) {
        2.0 + (t * t).sin()
    } else if t >= 24.0 {
        1.5 + (t * 1.7).sin()
    } else {
        0.0
    }
}

struct Play {
    file: &'static str,
    /// Wall time at auto start, relative to the scheduled match.
    late_s: i64,
    /// Seconds after auto start when each period ends or starts.
    auto_end: Option<f64>,
    build: &'static str,
    fault: bool,
}

fn write_log(path: &Path, play: &Play) {
    let mut rows = vec![(5, 0, play.build.as_bytes().to_vec())];
    let us = |t: f64| (AUTO_US as f64 + t * S) as u64;
    let pose: Vec<u8> = [4.37, 0.47, 1.57f64]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    rows.push((7, us(0.0), pose));
    rows.push((1, 0, vec![0]));
    rows.push((2, 0, vec![1]));
    if let Some(auto_end) = play.auto_end {
        for (t, enabled, auto) in [(0.0, 1, 1), (auto_end, 0, 1), (24.5, 1, 0), (40.0, 0, 0)] {
            rows.push((2, us(t), vec![auto]));
            rows.push((1, us(t), vec![enabled]));
        }
    }
    for i in -20..420 {
        let t = f64::from(i) / 10.0;
        let time = us(t);
        let epoch = (MATCH_TIME_S + play.late_s) * 1_000_000 + time as i64 - AUTO_US;
        rows.push((3, time, epoch.to_le_bytes().to_vec()));
        // The log sees each movement half a second later than the video.
        rows.push((4, time, speed(t - 0.5).to_le_bytes().to_vec()));
        let fault = f64::from(play.fault && (30.0..31.0).contains(&t));
        rows.push((6, time, fault.to_le_bytes().to_vec()));
    }
    rows.sort_by_key(|r| r.1);
    interpretation_fixture::write(
        path,
        &[
            ("/DriverStation/Enabled", "boolean"),
            ("/DriverStation/Autonomous", "boolean"),
            ("/SystemStats/EpochTimeMicros", "int64"),
            ("/RealOutputs/Drive/MeasuredLinearSpeed", "double"),
            ("/RealMetadata/GitSHA", "string"),
            ("/Turret/BootFault", "double"),
            ("/RealOutputs/Odometry/Robot", "struct:Pose2d"),
        ],
        &rows,
    );
}

fn export(key: &str, time: i64, team: i64) -> Vec<u8> {
    let (start, count) = (5, 405);
    let speeds: Vec<_> = (0..count - start).map(|i| speed(i as f64 / 10.0)).collect();
    let still = vec![4.0; speeds.len()];
    let meta = json!({"id":key,"exported_at":"2026-12-24T04:07:51+00:00","frames":count,"fps":10.0,
        "events":{"match_start":start},
        "events_t":{"match_start":0.5,"auto_end":20.5,"teleop_start":24.5,"match_end":40.5},
        "tba":{"time":time},
        "tables":{"scouting_summary":[{"slot":"B1","team":team}]}});
    let frames = json!({"id":key,"frames":count,"fps":10.0,"tracks_f0":start,
        "tracks":{"B1":{"x":still,"y":still,"sp":speeds,
            "status":"d".repeat(speeds.len()),"id_ok":"1".repeat(speeds.len())}},
        "launches":{"fields":["launch_frame","slot","target"],
            "rows":[[75,"B1","own_hub"],[85,"B1","own_hub"],[95,"B1","own_hub"]]}});
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, value) in [("meta.json", meta), ("frames.json", frames)] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(value.to_string().as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// A full first play, its replay stopped 11 s into auto, and a newer log that was never enabled.
fn library() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let plays = [
        ("Final 2", "21-00-00", -3600, Some(20.0), "aaa", false),
        ("Final 2 (2)", "22-00-00", 1, Some(11.0), "bbb", true),
        ("Final 2 (3)", "22-30-00", 1800, None, "bbb", false),
    ];
    for (session, time, late_s, auto_end, build, fault) in plays {
        let path = dir.path().join("log.wpilog");
        let play = Play {
            file: time,
            late_s,
            auto_end,
            build,
            fault,
        };
        write_log(&path, &play);
        db.upload(
            Upload {
                robot: "Hawk".into(),
                team: Some(2713),
                season: Some(2026),
                session: session.into(),
                filename: format!("akit_26-03-15_{}_new_e15.wpilog", play.file),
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
        let imported = db.scout_zip(&export(key, time, team)).unwrap();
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
    let field = rows(
        &router,
        &format!("SELECT field_id FROM fields WHERE source_id='{replay}' AND ends_with(name,'LinearSpeed')"),
    )
    .await;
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
                .replace("AUTO_US", &AUTO_US.to_string())
                .replace("MATCH_KEY", "2026new_f1m2")
                .replace("TEAM_NO", "2713")
                .replace("SPEED_ID", field[0][0].as_str().unwrap())
                .replace("EVENT_CODE", "2026new")
                .replace("SIGNAL_NAME", "/RealOutputs/Drive/MeasuredLinearSpeed")
        })
        .collect();
    assert_eq!(queries.len(), 8);

    let recordings = rows(&router, &queries[0]).await;
    assert_eq!(recordings[0][0], "Final 2 (3)", "newest first");
    let newest = queries[1].replace(&replay, &id(2, 0));
    let enabled = rows(&router, &newest).await;
    assert!(enabled.iter().all(|r| r[0] != id(2, 0)), "never enabled");
    let periods = rows(&router, &queries[1].replace(&id(0, 0), "none")).await;
    assert_eq!(periods[0][1], "auto");
    assert_eq!(periods[0][4], 11.0);

    let found = rows(&router, &queries[2]).await;
    assert_eq!(found[0][0], 1.0);
    assert_eq!(found[0][1], "2026new_f1m2");
    let first_play = rows(&router, &queries[2].replace(&replay, &id(0, 0))).await;
    assert!(first_play[0][0].as_f64().unwrap().abs() > 60.0, "no export");

    let seconds = rows(&router, &queries[3]).await;
    for r in &seconds[6..24] {
        assert_eq!(r[1], 0.0, "stopped: {r}");
    }
    let shots: i64 = seconds[7..10]
        .iter()
        .map(|r| r[5].as_str().unwrap().parse::<i64>().unwrap())
        .sum();
    assert_eq!(shots, 3);

    let lag = rows(&router, &queries[4]).await;
    assert_eq!(lag[0][0], 0.5);
    assert!(lag[0][2].as_f64().unwrap() > 0.95, "{}", lag[0]);

    let faults = rows(&router, &queries[5]).await;
    assert_eq!(faults[0][0], "/Turret/BootFault");
    assert_eq!(faults[0][1], "1");
    assert_eq!(faults[0][2], replay);
    let builds = rows(&router, &queries[6]).await;
    assert_eq!(builds[0][2], "aaa");
    assert_eq!(builds[1][2], "bbb");
    assert_eq!(rows(&router, &queries[7]).await.len(), 3);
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
        .split("## Read a struct value")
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
