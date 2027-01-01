//! One short match, seen by a robot log and by a scouting export.
use serde_json::json;
use std::{io::Write, path::Path};

#[path = "interpretation_fixture.rs"]
mod interpretation_fixture;

pub const MATCH_TIME_S: i64 = 1_773_613_932;
/// Log time when auto starts. The log sees everything LAG_US later than the video.
pub const AUTO_US: i64 = 100_000_000;
pub const LAG_US: i64 = 500_000;
const SECONDS: i32 = 60;

/// Speed in match seconds: uneven driving, stopped from 6 s until teleop.
pub fn speed(t: f64) -> f64 {
    if (0.0..6.0).contains(&t) {
        2.0 + (t * t).sin()
    } else if t >= 24.0 {
        1.5 + (t * 1.7).sin()
    } else {
        0.0
    }
}

/// Seconds shown by the match timer: auto, a pause, then teleop.
fn shown(t: i32) -> i32 {
    if t < 24 { (20 - t).max(0) } else { 164 - t }
}

pub struct Play {
    /// Seconds between the scheduled match and auto start on the log's clock.
    pub late_s: i64,
    /// Seconds after auto start when auto was disabled. The robot was never enabled without it.
    pub auto_end: Option<f64>,
    pub build: &'static str,
    /// The turret's connection flag is false for a second in teleop.
    pub dropout: bool,
    pub timer: bool,
    pub clock: bool,
    /// Extra delay of the log's speed.
    pub speed_late_s: f64,
    /// The log starts this long after auto does.
    pub starts_s: f64,
}

impl Default for Play {
    fn default() -> Self {
        Self {
            late_s: 1,
            auto_end: Some(20.0),
            build: "aaa",
            dropout: false,
            timer: true,
            clock: true,
            speed_late_s: 0.0,
            starts_s: -95.0,
        }
    }
}

pub fn write_log(path: &Path, play: &Play) {
    let us = |t: f64| (AUTO_US as f64 + t * 1e6) as u64;
    let lag = LAG_US as f64 / 1e6;
    let pose: Vec<u8> = [4.37, 0.47, 1.57f64]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let first = play.starts_s;
    let mut rows = vec![
        (us(first), 5, play.build.as_bytes().to_vec()),
        (us(0.0), 7, pose),
        (us(first), 1, vec![0]),
        (us(first), 2, vec![1]),
    ];
    if let Some(auto_end) = play.auto_end {
        for (t, enabled, auto) in [
            (0.0, 1, 1),
            (auto_end, 0, 1),
            (24.5, 1, 0),
            (f64::from(SECONDS), 0, 0),
        ] {
            rows.push((us(t), 2, vec![auto]));
            rows.push((us(t), 1, vec![enabled]));
        }
    }
    for i in -20..SECONDS * 10 + 20 {
        let t = f64::from(i) / 10.0;
        let time = us(t);
        if play.clock {
            let epoch = (MATCH_TIME_S + play.late_s) * 1_000_000 + time as i64 - AUTO_US;
            rows.push((time, 3, epoch.to_le_bytes().to_vec()));
        }
        let speed = speed(t - lag - play.speed_late_s);
        rows.push((time, 4, speed.to_le_bytes().to_vec()));
        let connected = !(play.dropout && (30.0..31.0).contains(&t));
        rows.push((time, 6, vec![u8::from(connected)]));
    }
    if play.timer {
        for t in 0..SECONDS {
            // The robot refreshes its timer every 0.6 s.
            let seen = ((f64::from(t) + lag) / 0.6).ceil() * 0.6;
            rows.push((us(seen), 8, f64::from(shown(t)).to_le_bytes().to_vec()));
        }
    }
    rows.retain(|r| r.0 >= us(first));
    rows.sort_by_key(|r| r.0);
    let rows: Vec<_> = rows
        .into_iter()
        .map(|(time, entry, value)| (entry, time, value))
        .collect();
    interpretation_fixture::write(
        path,
        &[
            ("/DriverStation/Enabled", "boolean"),
            ("/DriverStation/Autonomous", "boolean"),
            ("/SystemStats/EpochTimeMicros", "int64"),
            ("/RealOutputs/Drive/MeasuredLinearSpeed", "double"),
            ("/RealMetadata/GitSHA", "string"),
            ("/Turret/Connected", "boolean"),
            ("/RealOutputs/Odometry/Robot", "struct:Pose2d"),
            ("/DriverStation/MatchTime", "double"),
        ],
        &rows,
    );
}

/// A ZIP with one export at 10 frames per second. Auto starts at frame 5.
pub fn export(key: &str, time: i64, team: i64, timer: bool) -> Vec<u8> {
    let (start, count) = (5, 5 + SECONDS * 10);
    let speeds: Vec<_> = (0..count - start)
        .map(|i| speed(f64::from(i) / 10.0))
        .collect();
    let still = vec![4.0; speeds.len()];
    let meta = json!({"id":key,"exported_at":"2026-12-24T04:07:51+00:00","frames":count,"fps":10.0,
        "events":{"match_start":start,"auto_end":205,"teleop_start":245,"match_end":count},
        "events_t":{"match_start":0.5,"auto_end":20.5,"teleop_start":24.5,"match_end":60.5},
        "tba":{"time":time},
        "tables":{"scouting_summary":[{"slot":"B1","team":team}]}});
    let mut changes = vec![json!([0, null])];
    if timer {
        changes.extend((0..SECONDS).map(|t| json!([start + t * 10, shown(t)])));
    }
    let frames = json!({"id":key,"frames":count,"fps":10.0,"tracks_f0":start,
        "overlay":{"timer_s":changes},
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
