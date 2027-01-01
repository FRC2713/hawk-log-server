use super::*;
use crate::match_fixture::{AUTO_US, LAG_US, MATCH_TIME_S, Play, export, write_log};
use serde_json::{Value, json};

const KEY: &str = "2026new_f1m2";
const HOOT: &[u8] = include_bytes!("../../../../tests/fixtures/synthetic-two-double.hoot");

struct Library {
    dir: tempfile::TempDir,
    db: Store,
}

impl Library {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Store::open(dir.path()).unwrap();
        Self { dir, db }
    }

    fn log(&mut self, session: &str, number: i64, play: Play) -> String {
        let path = self.dir.path().join("log.wpilog");
        write_log(&path, &play);
        let bytes = std::fs::read(path).unwrap();
        self.upload(
            session,
            &format!("akit_26-03-15_22-00-00_new_e{number}.wpilog"),
            &bytes,
        )
    }

    fn upload(&mut self, session: &str, filename: &str, bytes: &[u8]) -> String {
        let upload = Upload {
            robot: "Hawk".into(),
            team: Some(2713),
            season: Some(2026),
            session: session.into(),
            filename: filename.into(),
        };
        self.db.upload(upload, bytes).unwrap().source_id
    }

    fn scout(&mut self, key: &str, time: i64, team: i64, timer: bool) {
        let zip = export(key, time, team, timer);
        let status = self.db.scout_zip(&zip).unwrap()[0]["status"].clone();
        assert_eq!(status, "imported");
    }

    fn rows(&self, sql: &str) -> Value {
        json!(self.db.reader().unwrap().query(sql).unwrap().rows)
    }

    /// Key, status, problem and method of one log.
    fn link(&self, source: &str) -> Value {
        self.rows(&format!(
            "SELECT match_key, match_status, match_problem, match_method FROM sources WHERE source_id='{source}'"
        ))[0]
            .clone()
    }

    fn start(&self, source: &str) -> i64 {
        self.rows(&format!(
            "SELECT match_start_us FROM sources WHERE source_id='{source}'"
        ))[0][0]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    }
}

#[test]
fn timer_links_the_play_that_was_scouted() {
    let mut library = Library::new();
    // The first play was stopped 42 minutes earlier and has the same match number.
    let first = library.log(
        "Final 2",
        15,
        Play {
            late_s: -2_500,
            ..Play::default()
        },
    );
    let replay = library.log("Final 2 (2)", 15, Play::default());
    let idle = library.log(
        "Final 2 (3)",
        15,
        Play {
            auto_end: None,
            ..Play::default()
        },
    );
    library.scout(KEY, MATCH_TIME_S, 2713, true);
    assert_eq!(library.link(&replay), json!([KEY, "linked", null, "timer"]));
    assert!((library.start(&replay) - AUTO_US - LAG_US).abs() < 150_000);
    assert_eq!(
        library.link(&first),
        json!([null, "check", "time_differs", null])
    );
    assert_eq!(library.link(&idle), json!([null, "not_linked", null, null]));

    // The order of imports doesn't matter, and nor does reopening the library.
    let before = library.rows("SELECT * FROM match_links ORDER BY source_id");
    let hash = library.rows("SELECT sha256 FROM scout_matches")[0][0].clone();
    library.db.reprocess_scout(hash.as_str().unwrap()).unwrap();
    library
        .db
        .conn
        .execute_batch(
            "DELETE FROM match_links; DELETE FROM scouting_timing; DELETE FROM scouting_clock",
        )
        .unwrap();
    let Library { dir, db } = library;
    drop(db);
    let db = Store::open(dir.path()).unwrap();
    let library = Library { dir, db };
    assert_eq!(
        library.rows("SELECT * FROM match_links ORDER BY source_id"),
        before
    );
    assert_eq!(
        library.rows("SELECT count(*), count(shown_s), min(match_time_us) FROM scout_clock"),
        json!([["61", "60", "-500000"]])
    );
}

#[test]
fn speed_and_enable_edges_replace_a_missing_timer() {
    for (log_timer, video_timer) in [(false, true), (true, false)] {
        let mut library = Library::new();
        let log = library.log(
            "Final 2",
            15,
            Play {
                timer: log_timer,
                ..Play::default()
            },
        );
        library.scout(KEY, MATCH_TIME_S, 2713, video_timer);
        assert_eq!(library.link(&log), json!([KEY, "linked", null, "speed"]));
        assert!((library.start(&log) - AUTO_US - LAG_US).abs() <= 100_000);
    }
}

#[test]
fn problems_are_reported_and_never_corrected() {
    let cases = [
        // Speed is a second late, so one of the clocks is wrong.
        (
            Play {
                speed_late_s: 1.0,
                ..Play::default()
            },
            2713,
            json!([KEY, "check", "timer_speed_differ", "timer"]),
        ),
        // Nothing in the video moves like this.
        (
            Play {
                speed_late_s: 20.0,
                ..Play::default()
            },
            2713,
            json!([KEY, "check", "speed_mismatch", "timer"]),
        ),
        (
            Play::default(),
            148,
            json!([null, "check", "team_missing", null]),
        ),
        // No wall clock, but the number and the movement agree.
        (
            Play {
                clock: false,
                ..Play::default()
            },
            2713,
            json!([KEY, "linked", null, "timer"]),
        ),
    ];
    for (play, team, expected) in cases {
        let mut library = Library::new();
        let log = library.log("Final 2", 15, play);
        library.scout(KEY, MATCH_TIME_S, team, true);
        assert_eq!(library.link(&log), expected);
    }
}

#[test]
fn a_clock_match_with_another_number_is_checked() {
    let mut library = Library::new();
    let log = library.log("Final 1", 14, Play::default());
    library.scout(KEY, MATCH_TIME_S, 2713, true);
    assert_eq!(library.link(&log), json!([KEY, "linked", null, "timer"]));
    library.scout("2026new_f1m1", MATCH_TIME_S - 1_700, 2713, true);
    assert_eq!(
        library.link(&log),
        json!([KEY, "check", "time_differs", "timer"])
    );
}

#[test]
fn hoot_logs_use_the_aligned_wpilog() {
    let mut library = Library::new();
    library.scout(KEY, MATCH_TIME_S, 2713, true);
    let log = library.log("Final 2", 15, Play::default());
    let hoot = library.upload("Final 2", "bus.hoot", HOOT);
    assert_eq!(library.link(&hoot), json!([null, "not_linked", null, null]));
    library
        .db
        .conn
        .execute_batch(&format!(
            "UPDATE alignments SET offset_us=0 WHERE source_id='{log}';
             UPDATE alignments SET offset_us=7000000 WHERE source_id='{hoot}'"
        ))
        .unwrap();
    recompute_source(&library.db.conn, &log).unwrap();
    assert_eq!(library.link(&hoot), json!([KEY, "linked", null, "timer"]));
    assert_eq!(library.start(&hoot), library.start(&log) - 7_000_000);
}
