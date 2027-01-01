use super::*;
use serde_json::{Value, json};

const S: i64 = 1_000_000;
const MS: i64 = 1_000;

/// A device that reports every `every` from 0 to 100 s, apart from the given gaps.
fn device(every: i64, gaps: &[Span]) -> Heartbeat {
    let silent: i64 = gaps.iter().map(length).sum();
    Heartbeat {
        first: 0,
        last: 100 * S,
        samples: (100 * S - silent) / every + 1 + gaps.len() as i64,
        gaps: gaps
            .iter()
            .filter(|g| length(g) > MIN_GAP_US)
            .copied()
            .collect(),
    }
}

fn found(devices: &[Heartbeat]) -> Vec<(Option<usize>, Span, bool)> {
    find_silences(devices)
        .into_iter()
        .map(|s| (s.device, s.span, s.returned))
        .collect()
}

#[test]
fn a_device_gap_is_separate_from_a_bus_gap() {
    let steady = || device(20 * MS, &[]);
    let gap = (10 * S, 12 * S);
    assert_eq!(
        found(&[steady(), device(20 * MS, &[gap]), steady()]),
        [(Some(1), gap, true)]
    );
    // Each device stops and starts at a slightly different time.
    let shared: Vec<_> = (0..3)
        .map(|i| device(20 * MS, &[(10 * S + i * 10 * MS, 12 * S + i * 10 * MS)]))
        .collect();
    assert_eq!(found(&shared), [(None, (10_020 * MS, 12 * S), true)]);
    // One device was already silent when the bus stopped, and stayed silent after it.
    let long = (5 * S, 20 * S);
    let bus = (10 * S, 11 * S);
    assert_eq!(
        found(&[
            device(20 * MS, &[bus]),
            device(4 * MS, &[bus]),
            device(20 * MS, &[long])
        ]),
        [(None, bus, true), (Some(2), long, true)]
    );
}

#[test]
fn one_survivor_cannot_stand_in_for_the_bus() {
    let dead = Heartbeat {
        last: 20 * S,
        samples: 1001,
        ..device(20 * MS, &[])
    };
    let gap = (50 * S, 52 * S);
    assert_eq!(
        found(&[dead, device(20 * MS, &[gap])]),
        [(Some(0), (20 * S, 100 * S), false), (Some(1), gap, true)]
    );
    assert_eq!(found(&[device(20 * MS, &[gap])]), [(Some(0), gap, true)]);
    assert_eq!(found(&[]), []);
}

#[test]
fn the_limit_follows_each_device_rate() {
    let gap = (10 * S, 10 * S + 300 * MS);
    let fast = || device(4 * MS, &[]);
    assert_eq!(found(&[fast(), device(100 * MS, &[gap])]), []);
    assert_eq!(
        found(&[fast(), device(20 * MS, &[gap])]),
        [(Some(1), gap, true)]
    );
    // The slow device's own gap is longer than the bus gap, but not by a missed beat.
    let bus = (10 * S, 10 * S + 450 * MS);
    let slow = (10 * S - 90 * MS, 10 * S + 460 * MS);
    assert_eq!(
        found(&[
            device(4 * MS, &[bus]),
            device(4 * MS, &[bus]),
            device(100 * MS, &[slow])
        ]),
        [(None, bus, true)]
    );
    // A signal with no steady rate says nothing.
    let sparse = Heartbeat {
        first: 0,
        last: 100 * S,
        samples: 2,
        gaps: vec![(0, 100 * S)],
    };
    assert_eq!(found(&[fast(), sparse]), []);
}

/// A library with one empty Hoot recording to fill with signals.
struct Bench {
    _dir: tempfile::TempDir,
    db: Store,
    source: String,
    key: i64,
}

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Store::open(dir.path()).unwrap();
        let source = db
            .upload(
                Upload {
                    robot: "Hawk".into(),
                    team: None,
                    season: None,
                    session: "Q1".into(),
                    filename: "bus.hoot".into(),
                },
                include_bytes!("../../../../tests/fixtures/synthetic-two-double.hoot"),
            )
            .unwrap()
            .source_id;
        for table in ["telemetry.field_stats", "fields", "telemetry.device_scans"] {
            db.conn
                .execute_batch(&format!("DELETE FROM {table}"))
                .unwrap();
        }
        Self {
            _dir: dir,
            db,
            source,
            key: 1_000,
        }
    }

    fn sql(&self, sql: &str) {
        self.db.conn.execute_batch(sql).unwrap();
    }

    /// Samples every `every` from 0 to 10 s, with a value or nothing at each time in ms.
    fn signal(&mut self, name: &str, every: i64, value: impl Fn(i64) -> Option<f64>) {
        self.key += 1;
        let (key, source) = (self.key, &self.source);
        self.sql(&format!(
            "INSERT INTO fields VALUES ('f{key}','{source}','{name}','double','',0,{key});
             INSERT INTO telemetry.double_fields VALUES ({key},'{source}','f{key}')"
        ));
        let mut samples = self
            .db
            .conn
            .appender_to_db("hoot_doubles", "telemetry")
            .unwrap();
        for (i, ms) in (0..=10_000).step_by(every as usize).enumerate() {
            if let Some(v) = value(ms) {
                samples
                    .append_row(params![key, i as i64, ms * MS, v])
                    .unwrap();
            }
        }
        samples.flush().unwrap();
    }

    fn scan(&self) {
        self.sql("DELETE FROM telemetry.device_scans; DELETE FROM telemetry.device_periods; DELETE FROM telemetry.field_stats");
        summaries::insert(&self.db.conn, &self.source).unwrap();
        insert(&self.db.conn, &self.source).unwrap();
    }

    fn rows(&self, sql: &str) -> Value {
        json!(self.db.reader().unwrap().query(sql).unwrap().rows)
    }
}

#[test]
fn faults_stop_at_a_silence_and_old_sticky_faults_are_ignored() {
    let mut bench = Bench::new();
    let silent = |ms: i64| (4_001..8_000).contains(&ms);
    bench.signal("device_1_supply_voltage", 20, |_| Some(12.0));
    bench.signal("device_2_supply_voltage", 20, |ms| {
        (!silent(ms)).then_some(12.0)
    });
    // On in the last sample before the silence, off after it.
    bench.signal("device_2_fault_stator_curr_limit", 250, |ms| {
        (!silent(ms)).then_some(f64::from(ms == 4_000))
    });
    bench.signal("device_2_fault_boot_during_enable", 250, |ms| {
        (!silent(ms)).then_some(f64::from((8_250..8_750).contains(&ms)))
    });
    // The live fault already reports this one.
    bench.signal("device_2_sticky_fault_boot_during_enable", 250, |ms| {
        (!silent(ms)).then_some(f64::from(ms >= 8_250))
    });
    bench.signal("device_1_sticky_fault_hardware", 250, |_| Some(1.0));
    bench.signal("device_1_sticky_fault_undervoltage", 250, |ms| {
        Some(f64::from(ms >= 6_000))
    });
    bench.scan();
    assert_eq!(
        bench.rows(
            "SELECT device, problem, signal, start_us, stop_us, samples, routine, restarted
             FROM device_periods ORDER BY start_us"
        ),
        json!([
            [
                "device_2",
                "silent",
                "device_2_supply_voltage",
                "4000000",
                "8000000",
                null,
                false,
                true
            ],
            [
                "device_2",
                "fault",
                "device_2_fault_stator_curr_limit",
                "4000000",
                "4000000",
                "1",
                true,
                false
            ],
            [
                "device_1",
                "latched",
                "device_1_sticky_fault_undervoltage",
                "6000000",
                "6000000",
                "1",
                false,
                false
            ],
            [
                "device_2",
                "fault",
                "device_2_fault_boot_during_enable",
                "8250000",
                "8500000",
                "2",
                false,
                false
            ]
        ])
    );
    assert_eq!(
        bench.rows("SELECT devices FROM telemetry.device_scans"),
        json!([["2"]])
    );
}

#[test]
fn enabled_time_comes_from_the_recording_and_offsets_apply_at_once() {
    let mut bench = Bench::new();
    for id in 1..=2 {
        bench.signal(&format!("device_{id}_supply_voltage"), 20, |ms| {
            (id == 1 || !(2_001..7_000).contains(&ms)).then_some(12.0)
        });
    }
    let source = &bench.source;
    bench.sql(&format!(
        "INSERT INTO fields VALUES ('mode','{source}','RobotMode','string','',0,1);
         INSERT INTO telemetry.samples BY NAME SELECT '{source}' AS source_id, 'mode' AS field_id,
             i AS source_sequence, i*1000000 AS source_time_us,
             CASE WHEN i < 1 THEN 'Disabled' WHEN i < 4 THEN 'Autonomous' WHEN i < 5 THEN 'Disabled' ELSE 'Teleop' END AS value_varchar
         FROM range(0, 11) AS t(i)"
    ));
    bench.scan();
    let sql = "SELECT device, auto_us, teleop_us, session_start_us FROM device_periods";
    assert_eq!(
        bench.rows(sql),
        json!([["device_2", "2000000", "2000000", null]])
    );
    bench.sql("UPDATE alignments SET offset_us=5");
    assert_eq!(bench.rows(sql)[0][3], "2000005");
}

#[test]
fn a_gap_in_the_whole_file_is_not_a_bus_problem() {
    for (logged, problem) in [(true, "silent"), (false, "log_gap")] {
        let mut bench = Bench::new();
        let silent = |ms: i64| (4_001..6_000).contains(&ms);
        for id in 1..=3 {
            bench.signal(&format!("device_{id}_supply_voltage"), 20, |ms| {
                (!silent(ms)).then_some(12.0)
            });
        }
        let source = &bench.source;
        bench.sql(&format!(
            "INSERT INTO fields VALUES ('enable','{source}','RobotEnable','boolean','',0,1);
             INSERT INTO telemetry.samples BY NAME SELECT '{source}' AS source_id, 'enable' AS field_id,
                 i AS source_sequence, i*20000 AS source_time_us, false AS value_boolean
             FROM range(0, 501) AS t(i) WHERE {logged} OR i <= 200 OR i >= 300"
        ));
        bench.scan();
        assert_eq!(
            bench.rows("SELECT device, problem, periods, total_us FROM device_problems"),
            json!([[null, problem, "1", "2000000"]])
        );
    }
}

#[test]
fn wpilog_flags_report_changes_and_reprocessing_replaces_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(dir.path()).unwrap();
    let path = dir.path().join("flags.wpilog");
    let flag = |value: u8| vec![value];
    crate::fixture::metadata_fixture(&path, &[("/Turret/Connected", "boolean", flag(1))]);
    let receipt = db
        .upload(
            Upload {
                robot: "Hawk".into(),
                team: None,
                season: None,
                session: "Q1".into(),
                filename: "flags.wpilog".into(),
            },
            &std::fs::read(path).unwrap(),
        )
        .unwrap();
    let source = &receipt.source_id;
    let rows = |db: &Store, sql: &str| json!(db.reader().unwrap().query(sql).unwrap().rows);
    let found =
        "SELECT device, problem, start_us, stop_us, returned FROM device_periods ORDER BY start_us";
    assert_eq!(rows(&db, found), json!([]));
    db.conn
        .execute_batch(&format!(
            "INSERT INTO telemetry.samples BY NAME SELECT source_id, field_id, t AS source_sequence,
                 t*1000000 AS source_time_us, t=7 AS value_boolean
             FROM fields, unnest([5, 7, 60]) AS v(t);
             UPDATE source_files SET end_us=90000000;
             DELETE FROM telemetry.device_scans"
        ))
        .unwrap();
    // A long gap between changes is normal, so only the flag's own values count.
    fill_missing(&db.conn).unwrap();
    fill_missing(&db.conn).unwrap();
    assert_eq!(
        rows(&db, found),
        json!([
            [
                "/Turret/Connected",
                "disconnected",
                "5000000",
                "7000000",
                true
            ],
            [
                "/Turret/Connected",
                "disconnected",
                "60000000",
                "90000000",
                false
            ]
        ])
    );
    db.reprocess(&receipt.sha256).unwrap();
    assert_eq!(rows(&db, found), json!([]));
    assert_eq!(
        rows(
            &db,
            &format!("SELECT devices FROM telemetry.device_scans WHERE source_id='{source}'")
        ),
        json!([["1"]])
    );
}
