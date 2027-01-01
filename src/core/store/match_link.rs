//! Link each robot log to its scouting export and place it on the match video's clock.
//!
//! Every match has the same countdown, so the wall clock chooses the match. The countdown then
//! sets the offset, and robot speed checks both.
use super::scouting::named_match;
use super::*;
use fit::{Line, SpeedFit, Tick, TimerFit};

mod fit;

/// How far a match can start from its scheduled time on the robot's clock.
const CLOCK_WINDOW_US: i64 = 120_000_000;
/// Auto, the pause, teleop and the final buzzer.
const MATCH_US: i64 = 170_000_000;
/// The lowest true pair measured 0.72 and the highest wrong one 0.59.
const MIN_CORRELATION: f64 = 0.65;
const MAX_DIFFERENCE_US: i64 = 500_000;
const FIT_ERROR_US: i64 = 200_000;
/// The robot can be enabled this long after the match clock starts.
const EDGE_ERROR_US: i64 = 1_500_000;

#[derive(Default)]
struct Link {
    match_key: Option<String>,
    scout: Option<String>,
    numbered: Option<String>,
    problem: Option<&'static str>,
    method: Option<&'static str>,
    line: Option<Line>,
    timer: Option<TimerFit>,
    speed: Option<SpeedFit>,
    wall_delta: Option<i64>,
}

impl Link {
    fn status(&self) -> &'static str {
        match (&self.match_key, self.problem) {
            (_, Some(_)) => "check",
            (Some(_), None) => "linked",
            (None, None) => "not_linked",
        }
    }

    fn save(&self, conn: &Connection, source: &str, line: Option<Line>) -> Result<()> {
        conn.execute(
            "INSERT INTO match_links VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                source,
                self.match_key,
                self.scout,
                self.numbered,
                self.status(),
                self.problem,
                self.method,
                line.map(|l| l.start_us),
                line.map(|l| l.rate),
                self.timer.as_ref().map(|t| t.ticks as i64),
                self.timer.as_ref().map(|t| t.rejected as i64),
                self.speed.as_ref().map(|s| s.correlation),
                self.speed.as_ref().map(|s| s.difference_us),
                self.wall_delta,
                self.method.map(|m| if m == "enable_edges" {
                    EDGE_ERROR_US
                } else {
                    FIT_ERROR_US
                })
            ],
        )?;
        Ok(())
    }
}

struct Log {
    source: String,
    wpilog: bool,
    offset_us: Option<i64>,
    /// Wall clock at log time zero.
    recorded_us: Option<i64>,
    team: Option<i32>,
    numbered: Option<String>,
}

/// What one WPILog recorded about a match, in log time order.
#[derive(Default)]
struct Evidence {
    /// Enabled and autonomous after each change.
    modes: Vec<(i64, bool, bool)>,
    /// Teleop, seconds left and time.
    timer: Vec<(bool, i64, i64)>,
    speed: Vec<(i64, f64)>,
}

impl Evidence {
    fn load(conn: &Connection, source: &str) -> Result<Self> {
        let fields = conn
            .prepare(
                r"SELECT field_id, name FROM fields WHERE source_id=? AND (
                     name IN ('/DriverStation/MatchTime','/DriverStation/Enabled','/DriverStation/Autonomous')
                     OR regexp_matches(name, '/MeasuredLinearSpeed$|/Module\d+/DriveVelocityRadPerSec$'))
                  ORDER BY name",
            )?
            .query_map([source], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<duckdb::Result<Vec<(String, String)>>>()?;
        // One chassis speed is best. Otherwise average every module's wheel speed.
        let chassis = fields
            .iter()
            .find(|f| f.1.ends_with("/MeasuredLinearSpeed"))
            .map(|f| f.0.as_str());
        let names: HashMap<_, _> = fields
            .iter()
            .filter(|(id, name)| {
                name.starts_with("/DriverStation/") || chassis.is_none_or(|c| c == id)
            })
            .map(|(id, name)| (id.as_str(), name.as_str()))
            .collect();
        let mut evidence = Self::default();
        if names.is_empty() {
            return Ok(evidence);
        }
        let ids: Vec<_> = names.keys().map(|id| literal(id)).collect();
        let mut samples = conn.prepare(&format!(
            "SELECT field_id, source_time_us,
                    coalesce(value_double, value_float::DOUBLE, value_bigint::DOUBLE, value_boolean::INT::DOUBLE)
             FROM telemetry.samples WHERE source_id=? AND field_id IN ({})
             ORDER BY source_time_us, source_sequence",
            ids.join(",")
        ))?;
        let mut rows = samples.query([source])?;
        let (mut enabled, mut auto) = (false, false);
        while let Some(row) = rows.next()? {
            let field: String = row.get(0)?;
            let time: i64 = row.get(1)?;
            let Some(value) = row.get::<_, Option<f64>>(2)?.filter(|v| v.is_finite()) else {
                continue;
            };
            match names[field.as_str()] {
                "/DriverStation/MatchTime" => {
                    evidence.timer.push((!auto, value.round() as i64, time));
                    continue;
                }
                "/DriverStation/Enabled" => enabled = value != 0.0,
                "/DriverStation/Autonomous" => auto = value != 0.0,
                _ => {
                    evidence.speed.push((time, value.abs()));
                    continue;
                }
            }
            evidence.modes.push((time, enabled, auto));
        }
        Ok(evidence)
    }

    fn between(&self, from: i64, to: i64) -> Self {
        fn part<T: Copy>(rows: &[T], time: impl Fn(&T) -> i64, from: i64, to: i64) -> Vec<T> {
            let start = rows.partition_point(|r| time(r) < from);
            let stop = rows.partition_point(|r| time(r) <= to);
            rows[start..stop.max(start)].to_vec()
        }
        Self {
            modes: part(&self.modes, |r| r.0, from, to),
            timer: part(&self.timer, |r| r.2, from, to),
            speed: part(&self.speed, |r| r.0, from, to),
        }
    }

    fn enabled_at(&self) -> Option<i64> {
        self.modes.iter().find(|m| m.1).map(|m| m.0)
    }

    /// The last time the robot was enabled for auto. Earlier ones can be tests before the match.
    fn auto_start(&self) -> Option<i64> {
        let mut enabled = false;
        let mut start = None;
        for &(time, on, auto) in &self.modes {
            if on && auto && !enabled {
                start = Some(time);
            }
            enabled = on;
        }
        start
    }
}

/// The active export of one match.
struct Export {
    key: String,
    hash: String,
    scheduled_us: Option<i64>,
    has_cuts: bool,
    fps: f64,
    match_start: Option<i64>,
    teleop_start: Option<i64>,
    lists_team: bool,
}

fn exports(conn: &Connection, team: i32, numbered: Option<&str>) -> Result<Vec<Export>> {
    Ok(conn
        .prepare(
            "SELECT m.match_key, m.sha256, t.scheduled_us, t.has_cuts, t.fps, t.match_start,
                    t.teleop_start, coalesce(bool_or(s.team = ?1), false) AS lists_team
             FROM scout_matches m JOIN scouting_timing t USING(sha256)
             JOIN scouting_teams s USING(sha256)
             GROUP BY ALL HAVING lists_team OR m.match_key = ?2 ORDER BY m.match_key",
        )?
        .query_map(params![team, numbered], |r| {
            Ok(Export {
                key: r.get(0)?,
                hash: r.get(1)?,
                scheduled_us: r.get(2)?,
                has_cuts: r.get(3)?,
                fps: r.get(4)?,
                match_start: r.get(5)?,
                teleop_start: r.get(6)?,
                lists_team: r.get(7)?,
            })
        })?
        .collect::<duckdb::Result<_>>()?)
}

impl Export {
    fn link(&self, conn: &Connection, log: &Log, play: &Evidence) -> Result<Link> {
        let mut link = Link {
            match_key: Some(self.key.clone()),
            scout: Some(self.hash.clone()),
            ..Link::default()
        };
        if self.has_cuts {
            link.problem = Some("video_cuts");
            return Ok(link);
        }
        link.timer = fit::fit_timer(&fit::ticks(play.timer.iter().copied()), &self.ticks(conn)?);
        let line = link.timer.as_ref().map(|t| t.line).or_else(|| {
            Some(Line {
                start_us: play.auto_start()?,
                rate: 1.0,
            })
        });
        let Some(mut line) = line else {
            link.problem = Some("no_offset");
            return Ok(link);
        };
        let video = conn
            .prepare(
                "SELECT match_time_us, speed_mps FROM scouting_tracks
                 JOIN scouting_teams USING(sha256, slot)
                 WHERE sha256=? AND team=? AND NOT withheld AND id_ok
                   AND match_time_us IS NOT NULL AND isfinite(speed_mps)",
            )?
            .query_map(params![self.hash, log.team], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<duckdb::Result<Vec<(i64, f64)>>>()?;
        link.speed = fit::fit_speed(&play.speed, &video, line);
        link.method = Some("timer");
        if let Some(speed) = &link.speed {
            if speed.correlation < MIN_CORRELATION {
                link.problem = Some("speed_mismatch");
            } else if link.timer.is_none() {
                line.start_us += speed.difference_us;
                link.method = Some("speed");
            } else if speed.difference_us.abs() > MAX_DIFFERENCE_US {
                link.problem = Some("timer_speed_differ");
            }
        }
        if link.timer.is_none() && link.method == Some("timer") {
            link.method = Some("enable_edges");
        }
        link.line = Some(line);
        Ok(link)
    }

    fn ticks(&self, conn: &Connection) -> Result<Vec<Tick>> {
        let Some((start, teleop)) = self.match_start.zip(self.teleop_start) else {
            return Ok(Vec::new());
        };
        let teleop_us = ((teleop - start) as f64 * 1e6 / self.fps) as i64;
        let readings = conn
            .prepare(
                "SELECT match_time_us, shown_s FROM scouting_clock
                 WHERE sha256=? AND match_time_us IS NOT NULL AND shown_s IS NOT NULL
                 ORDER BY analysis_frame",
            )?
            .query_map([&self.hash], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<duckdb::Result<Vec<(i64, i64)>>>()?;
        Ok(fit::ticks(readings.into_iter().map(|(time, shown)| {
            // The timer changes to teleop just before the match does.
            (time >= teleop_us - 2_000_000, shown, time)
        })))
    }
}

fn link(conn: &Connection, log: &Log) -> Result<Link> {
    let evidence = Evidence::load(conn, &log.source)?;
    let unlinked = Link {
        numbered: log.numbered.clone(),
        ..Link::default()
    };
    // A practice log, or one where the robot never ran, has nothing to compare.
    let Some((enabled_at, team)) = evidence.enabled_at().zip(log.team) else {
        return Ok(unlinked);
    };
    let exports = exports(conn, team, log.numbered.as_deref())?;
    let mut found = Vec::new();
    for export in exports.iter().filter(|e| e.lists_team) {
        let Some((recorded, scheduled)) = log.recorded_us.zip(export.scheduled_us) else {
            continue;
        };
        let expected = scheduled - recorded;
        let play = evidence.between(
            expected - CLOCK_WINDOW_US,
            expected + MATCH_US + CLOCK_WINDOW_US,
        );
        if play.enabled_at().is_none() {
            continue;
        }
        let mut link = export.link(conn, log, &play)?;
        link.wall_delta = link.line.map(|l| l.start_us - expected);
        if link.wall_delta.is_none_or(|d| d.abs() <= CLOCK_WINDOW_US) {
            found.push(link);
        }
    }
    let numbered = exports
        .iter()
        .find(|e| Some(&e.key) == log.numbered.as_ref());
    let mut chosen = match found.len() {
        0 => {
            let Some(export) = numbered else {
                return Ok(unlinked);
            };
            if !export.lists_team {
                return Ok(Link {
                    problem: Some("team_missing"),
                    ..unlinked
                });
            }
            if let Some((recorded, scheduled)) = log.recorded_us.zip(export.scheduled_us) {
                return Ok(Link {
                    problem: Some("time_differs"),
                    wall_delta: Some(recorded + enabled_at - scheduled),
                    ..unlinked
                });
            }
            // Without a clock, only matching movement can confirm the number.
            let mut link = export.link(conn, log, &evidence)?;
            if link.problem.is_none() && link.speed.is_none() {
                link.problem = Some("unconfirmed");
            }
            link
        }
        1 => found.remove(0),
        _ => {
            return Ok(Link {
                problem: Some("several_matches"),
                ..unlinked
            });
        }
    };
    chosen.numbered = log.numbered.clone();
    if chosen.problem.is_none()
        && let Some(export) = numbered.filter(|e| Some(&e.key) != chosen.match_key.as_ref())
        && let Some((recorded, scheduled)) = log.recorded_us.zip(export.scheduled_us)
    {
        chosen.problem = Some("time_differs");
        chosen.wall_delta = Some(recorded + enabled_at - scheduled);
    }
    Ok(chosen)
}

/// Refit every log in a session. A Hoot log has no match timer, so it uses the WPILog's fit.
fn recompute(conn: &Connection, session: &str) -> Result<()> {
    let logs = conn
        .prepare(
            "SELECT s.source_id, s.format, s.offset_us, r.recorded_us, s.team, s.event_code,
                    s.session, s.filename, s.match_type, s.match_number, e.match_number
             FROM sources s JOIN sessions e USING(session_id) LEFT JOIN recordings r USING(source_id)
             WHERE s.session_id=? ORDER BY s.source_id",
        )?
        .query_map([session], |r| {
            Ok(Log {
                source: r.get(0)?,
                wpilog: r.get::<_, String>(1)? == "wpilog",
                offset_us: r.get(2)?,
                recorded_us: r.get(3)?,
                team: r.get(4)?,
                numbered: named_match(
                    r.get::<_, Option<String>>(5)?.as_deref(),
                    &r.get::<_, String>(6)?,
                    &r.get::<_, String>(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                ),
            })
        })?
        .collect::<duckdb::Result<Vec<_>>>()?;
    conn.execute(
        "DELETE FROM match_links WHERE source_id IN (SELECT source_id FROM alignments WHERE session_id=?)",
        [session],
    )?;
    let mut best: Option<(Link, i64)> = None;
    for log in logs.iter().filter(|log| log.wpilog) {
        let link = link(conn, log)?;
        link.save(conn, &log.source, link.line)?;
        // A restarted robot leaves two logs. The one with more of the match sets the clock.
        let score = |link: &Link| {
            link.match_key
                .as_ref()
                .map(|_| link.timer.as_ref().map_or(0, |t| t.ticks))
        };
        if let Some(offset) = log.offset_us
            && best.as_ref().is_none_or(|b| score(&link) > score(&b.0))
        {
            best = Some((link, offset));
        }
    }
    let unlinked = Link::default();
    for log in logs.iter().filter(|log| !log.wpilog) {
        match (&best, log.offset_us) {
            (Some((link, offset)), Some(own)) if link.match_key.is_some() => {
                let line = link.line.map(|l| Line {
                    start_us: l.start_us + offset - own,
                    ..l
                });
                link.save(conn, &log.source, line)?;
            }
            _ => unlinked.save(conn, &log.source, None)?,
        }
    }
    Ok(())
}

pub(super) fn recompute_source(conn: &Connection, source: &str) -> Result<()> {
    let session: String = conn.query_row(
        "SELECT session_id FROM alignments WHERE source_id=?",
        [source],
        |r| r.get(0),
    )?;
    recompute(conn, &session)
}

fn recompute_sessions(conn: &Connection, sql: &str, args: impl duckdb::Params) -> Result<()> {
    let sessions = conn
        .prepare(sql)?
        .query_map(args, |r| r.get::<_, String>(0))?
        .collect::<duckdb::Result<Vec<_>>>()?;
    for session in sessions {
        recompute(conn, &session)?;
    }
    Ok(())
}

/// Refit the logs that a new or reprocessed export could belong to.
pub(super) fn recompute_match(conn: &Connection, key: &str, hash: &str) -> Result<()> {
    recompute_sessions(
        conn,
        "SELECT DISTINCT s.session_id FROM sources s
         LEFT JOIN match_links l USING(source_id), scouting_timing t
         WHERE t.sha256=?2 AND s.format='wpilog' AND (
             l.match_key=?1 OR l.numbered_key=?1
             OR s.team IN (SELECT team FROM scouting_teams WHERE sha256=?2)
                AND s.recorded_us <= t.scheduled_us + ?3
                AND s.recorded_us + s.end_us - s.start_us >= t.scheduled_us - ?4)
         ORDER BY ALL",
        params![key, hash, MATCH_US + CLOCK_WINDOW_US, CLOCK_WINDOW_US],
    )
}

pub(super) fn fill_missing(conn: &Connection) -> Result<()> {
    recompute_sessions(
        conn,
        "SELECT DISTINCT session_id FROM alignments ANTI JOIN match_links USING(source_id) ORDER BY ALL",
        [],
    )
}

#[cfg(test)]
mod tests;
