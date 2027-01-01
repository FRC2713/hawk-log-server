//! Find when devices stopped reporting and when their faults were active, once per import.
//!
//! Every CTRE device repeats its supply voltage at a steady rate, so a long gap means it stopped
//! reporting. That can be power, wiring or the bus. WPILogs record only changes, so a gap there
//! means nothing and only flags are read.
use super::*;

/// The shortest silence worth reporting, and how many heartbeats it must miss.
const MIN_GAP_US: i64 = 250_000;
const MISSED_BEATS: i64 = 5;
/// A boot fault this soon after a silence means the device restarted.
const RESTART_US: i64 = 2_000_000;

type Span = (i64, i64);

/// One device's supply voltage: its samples and every gap over `MIN_GAP_US`.
#[derive(Debug, Default)]
struct Heartbeat {
    first: i64,
    last: i64,
    samples: i64,
    gaps: Vec<Span>,
}

impl Heartbeat {
    /// The longest normal gap, or None when the signal never had a steady rate.
    fn limit(&self) -> Option<i64> {
        let beats = self.samples - 1 - self.gaps.len() as i64;
        let silent: i64 = self.gaps.iter().map(length).sum();
        (beats > 0)
            .then(|| (MISSED_BEATS * (self.last - self.first - silent) / beats).max(MIN_GAP_US))
    }
}

#[derive(Debug, PartialEq)]
struct Silence {
    /// Index of the device. None is the whole bus.
    device: Option<usize>,
    span: Span,
    returned: bool,
}

fn length(span: &Span) -> i64 {
    span.1 - span.0
}

fn overlap(a: Span, b: Span) -> i64 {
    (a.1.min(b.1) - a.0.max(b.0)).max(0)
}

/// Separate devices that went silent alone from gaps shared by the whole bus.
fn find_silences(devices: &[Heartbeat]) -> Vec<Silence> {
    let steady: Vec<_> = devices
        .iter()
        .enumerate()
        .filter_map(|(i, d)| Some((i, d, d.limit()?)))
        .collect();
    let (Some(start), Some(end)) = (
        steady.iter().map(|d| d.1.first).min(),
        steady.iter().map(|d| d.1.last).max(),
    ) else {
        return Vec::new();
    };
    // A device that starts late or stops early was also silent.
    let silent: Vec<Vec<Span>> = steady
        .iter()
        .map(|(_, d, _)| {
            let mut spans = vec![(start, d.first)];
            spans.extend(&d.gaps);
            spans.push((d.last, end));
            spans.retain(|s| length(s) > MIN_GAP_US);
            spans
        })
        .collect();
    let bus = shared(&silent);
    let mut found: Vec<_> = bus
        .iter()
        .map(|&span| Silence {
            device: None,
            span,
            returned: true,
        })
        .collect();
    for ((device, d, limit), spans) in steady.iter().zip(silent) {
        for span in spans {
            let alone = length(&span) - bus.iter().map(|&b| overlap(span, b)).sum::<i64>();
            if alone > *limit {
                found.push(Silence {
                    device: Some(*device),
                    span,
                    returned: span.0 != d.last,
                });
            }
        }
    }
    found
}

/// Spans when every device was silent, and at least two had been reporting just before. One
/// surviving device can't stand in for the bus.
fn shared(silent: &[Vec<Span>]) -> Vec<Span> {
    let mut edges: Vec<_> = silent
        .iter()
        .flatten()
        .flat_map(|s| [(s.0, 1i32), (s.1, -1)])
        .collect();
    edges.sort_unstable();
    let mut count = 0;
    let mut start = None;
    let mut spans = Vec::new();
    for (time, change) in edges {
        count += change;
        if count as usize == silent.len() {
            start = Some(time);
        } else if let Some(from) = start.take()
            && time > from
        {
            let fresh = silent
                .iter()
                .flatten()
                .filter(|s| (from - MIN_GAP_US..=from).contains(&s.0))
                .count();
            if fresh >= 2 {
                spans.push((from, time));
            }
        }
    }
    spans
}

/// A device name and what is wrong with it, or the whole bus when there is no device.
struct Problem<'a> {
    device: Option<&'a str>,
    kind: &'static str,
    signal: &'a str,
    span: Span,
    samples: Option<i64>,
    returned: bool,
    restarted: bool,
}

struct Writer<'a> {
    source: &'a str,
    /// Start, stop and whether it is auto.
    enabled: Vec<(i64, i64, bool)>,
    rows: duckdb::Appender<'a>,
}

impl Writer<'_> {
    fn add(&mut self, p: Problem) -> Result<()> {
        let during = |auto: bool| -> i64 {
            self.enabled
                .iter()
                .filter(|e| e.2 == auto)
                .map(|e| overlap(p.span, (e.0, e.1)))
                .sum()
        };
        self.rows.append_row(params![
            self.source,
            p.device,
            p.kind,
            p.signal,
            p.span.0,
            p.span.1,
            p.samples,
            during(true),
            during(false),
            p.returned,
            p.restarted
        ])?;
        Ok(())
    }
}

pub(super) fn insert(conn: &Connection, source: &str) -> Result<()> {
    let format: String = conn.query_row(
        "SELECT format FROM source_files WHERE source_id=?",
        [source],
        |r| r.get(0),
    )?;
    let hoot = format == "hoot";
    let mut writer = Writer {
        source,
        enabled: if hoot {
            hoot_modes(conn, source)?
        } else {
            log_modes(conn, source)?
        },
        rows: conn.appender_to_db("device_periods", "telemetry")?,
    };
    let checked = if hoot {
        scan_hoot(conn, source, &mut writer)?
    } else {
        scan_flags(conn, source, &mut writer)?
    };
    writer.rows.flush()?;
    conn.execute(
        "INSERT INTO telemetry.device_scans VALUES (?, ?)",
        params![source, checked as i64],
    )?;
    Ok(())
}

fn hoot_modes(conn: &Connection, source: &str) -> Result<Vec<(i64, i64, bool)>> {
    let mut samples = conn.prepare(
        "SELECT source_time_us, value_varchar FROM telemetry.clock_inputs
         WHERE field_id IN (SELECT field_id FROM fields WHERE source_id=? AND name='RobotMode')
         ORDER BY source_time_us, source_sequence",
    )?;
    let mut rows = samples.query([source])?;
    let mut spans: Vec<(i64, i64, bool)> = Vec::new();
    let mut open = None;
    while let Some(row) = rows.next()? {
        let time: i64 = row.get(0)?;
        let mode = match row.get::<_, Option<String>>(1)?.as_deref() {
            Some("Autonomous") => Some(true),
            Some("Teleop") => Some(false),
            _ => None,
        };
        if let Some(last) = spans.last_mut()
            && open.is_some()
        {
            last.1 = time;
        }
        if mode != open {
            open = mode;
            if let Some(auto) = mode {
                spans.push((time, time, auto));
            }
        }
    }
    Ok(spans)
}

fn log_modes(conn: &Connection, source: &str) -> Result<Vec<(i64, i64, bool)>> {
    Ok(conn
        .prepare(
            "SELECT start_us, stop_us, mode='auto' FROM periods
             WHERE source_id=? AND mode IN ('auto','teleop') ORDER BY start_us",
        )?
        .query_map([source], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<duckdb::Result<_>>()?)
}

/// Gaps over `MIN_GAP_US` in each signal, in time order.
fn gaps(conn: &Connection, table: &str, key: &str, keys: &str) -> Result<Vec<(String, Span)>> {
    Ok(conn
        .prepare(&format!(
            "SELECT {key}::VARCHAR, source_time_us,
                    lead(source_time_us) OVER (PARTITION BY {key} ORDER BY source_time_us) AS next
             FROM {table} WHERE {key} IN ({keys})
             QUALIFY next - source_time_us > {MIN_GAP_US} ORDER BY ALL"
        ))?
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
        .collect::<duckdb::Result<_>>()?)
}

fn scan_hoot(conn: &Connection, source: &str, writer: &mut Writer) -> Result<usize> {
    let mut names = Vec::new();
    let mut keys = Vec::new();
    let mut devices = Vec::new();
    let mut beats = conn.prepare(
        r"SELECT k.field_key::VARCHAR, f.name, t.first_us, t.last_us, t.sample_count
          FROM fields f JOIN telemetry.double_fields k USING(field_id)
          JOIN telemetry.field_stats t USING(field_id)
          WHERE f.source_id=? AND regexp_matches(f.name, '^[a-z0-9]+_\d+_supply_voltage$')
          ORDER BY f.name",
    )?;
    let mut rows = beats.query([source])?;
    while let Some(row) = rows.next()? {
        keys.push(row.get::<_, String>(0)?);
        names.push(row.get::<_, String>(1)?);
        devices.push(Heartbeat {
            first: row.get(2)?,
            last: row.get(3)?,
            samples: row.get(4)?,
            gaps: Vec::new(),
        });
    }
    if keys.is_empty() {
        return Ok(0);
    }
    for (key, span) in gaps(conn, "telemetry.hoot_doubles", "field_key", &keys.join(","))? {
        if let Some(i) = keys.iter().position(|k| *k == key) {
            devices[i].gaps.push(span);
        }
    }
    // The logger itself writes RobotEnable, so a gap there is in the file and not on the bus.
    let log_gaps = gaps(
        conn,
        "telemetry.samples",
        "field_id",
        &format!(
            "SELECT field_id FROM fields WHERE source_id={} AND name='RobotEnable'",
            literal(source)
        ),
    )?;
    let faults = fault_runs(conn, source, &names, &devices)?;
    for silence in find_silences(&devices) {
        let (start, stop) = silence.span;
        let Some(device) = silence.device else {
            let logged: i64 = log_gaps.iter().map(|g| overlap(g.1, silence.span)).sum();
            writer.add(Problem {
                device: None,
                kind: if logged * 2 > stop - start {
                    "log_gap"
                } else {
                    "silent"
                },
                signal: "supply_voltage",
                span: silence.span,
                samples: None,
                returned: true,
                restarted: false,
            })?;
            continue;
        };
        let name = device_name(&names[device]);
        writer.add(Problem {
            device: Some(name),
            kind: "silent",
            signal: &names[device],
            span: silence.span,
            samples: None,
            returned: silence.returned,
            restarted: silence.returned
                && faults.iter().any(|f| {
                    f.signal.starts_with(&format!("{name}_fault_boot"))
                        && (stop..=stop + RESTART_US).contains(&f.span.0)
                }),
        })?;
    }
    for run in &faults {
        writer.add(Problem {
            device: Some(device_name(&run.signal)),
            kind: if run.latched { "latched" } else { "fault" },
            signal: &run.signal,
            span: run.span,
            samples: Some(run.samples),
            returned: true,
            restarted: false,
        })?;
    }
    Ok(names.len())
}

/// `device_52` from `device_52_supply_voltage`.
fn device_name(signal: &str) -> &str {
    let mut parts = signal.match_indices('_').map(|m| m.0);
    let end = parts.nth(1).unwrap_or(signal.len());
    &signal[..end]
}

struct FaultRun {
    signal: String,
    span: Span,
    samples: i64,
    latched: bool,
}

/// Runs of active samples, which arrive about four times a second. A fault is never carried
/// across a device's silence. A sticky fault counts only if it was set during the recording and
/// its live fault was never sampled.
fn fault_runs(
    conn: &Connection,
    source: &str,
    beats: &[String],
    devices: &[Heartbeat],
) -> Result<Vec<FaultRun>> {
    let signals: HashMap<i64, String> = conn
        .prepare(
            "SELECT k.field_key, f.name FROM fields f
             JOIN telemetry.double_fields k USING(field_id)
             JOIN telemetry.field_stats t USING(field_id)
             WHERE f.source_id=? AND t.max_value > 0 AND contains(f.name, '_fault_')
               AND NOT ends_with(f.name, '_fault_field')
               AND (t.min_value = 0 OR NOT contains(f.name, '_sticky_'))",
        )?
        .query_map([source], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<duckdb::Result<_>>()?;
    let mut runs: Vec<FaultRun> = Vec::new();
    if signals.is_empty() {
        return Ok(runs);
    }
    let silent: HashMap<_, _> = beats.iter().map(|b| device_name(b)).zip(devices).collect();
    let keys: Vec<_> = signals.keys().map(i64::to_string).collect();
    let mut samples = conn.prepare(&format!(
        "SELECT field_key, source_time_us, value_double FROM telemetry.hoot_doubles
         WHERE field_key IN ({}) ORDER BY field_key, source_time_us, source_sequence",
        keys.join(",")
    ))?;
    let mut rows = samples.query([])?;
    let mut previous: Option<(i64, i64, bool)> = None;
    while let Some(row) = rows.next()? {
        let (key, time): (i64, i64) = (row.get(0)?, row.get(1)?);
        let active = row.get::<_, Option<f64>>(2)?.is_some_and(|v| v != 0.0);
        let before = previous.replace((key, time, active)).filter(|p| p.0 == key);
        if !active {
            continue;
        }
        let signal = &signals[&key];
        let latched = signal.contains("_sticky_");
        let was_active = before.is_some_and(|b| b.2);
        if latched {
            if before.is_some() && !was_active {
                runs.push(FaultRun {
                    signal: signal.clone(),
                    span: (time, time),
                    samples: 1,
                    latched,
                });
            }
            continue;
        }
        let interrupted = before.is_some_and(|b| {
            silent
                .get(device_name(signal))
                .is_some_and(|d| d.gaps.iter().any(|&g| overlap(g, (b.1, time)) > 0))
        });
        match runs.last_mut() {
            Some(run) if was_active && !interrupted => {
                run.span.1 = time;
                run.samples += 1;
            }
            _ => runs.push(FaultRun {
                signal: signal.clone(),
                span: (time, time),
                samples: 1,
                latched,
            }),
        }
    }
    let live: std::collections::HashSet<_> = runs
        .iter()
        .filter(|r| !r.latched)
        .map(|r| r.signal.clone())
        .collect();
    runs.retain(|r| !r.latched || !live.contains(&r.signal.replace("_sticky_", "_")));
    Ok(runs)
}

/// WPILog flags hold their value until the next change. Some are also logged without changing.
fn scan_flags(conn: &Connection, source: &str, writer: &mut Writer) -> Result<usize> {
    let mut flags = conn.prepare(
        "WITH changes AS (
             SELECT f.name, t.field_id, t.source_time_us, t.source_sequence, t.value_boolean AS value,
                    lag(t.value_boolean) OVER w AS previous
             FROM telemetry.samples t JOIN fields f USING(field_id)
             WHERE t.source_id=?1 AND t.field_id IN (
                 SELECT field_id FROM fields WHERE source_id=?1 AND declared_type='boolean'
                   AND (ends_with(name, 'Connected') OR ends_with(name, '/BrownedOut'))
                   AND NOT starts_with(name, '/SystemStats/NTClients/'))
             WINDOW w AS (PARTITION BY t.field_id ORDER BY t.source_time_us, t.source_sequence)
             QUALIFY value IS DISTINCT FROM previous
         )
         SELECT name, source_time_us, coalesce(next, (SELECT end_us FROM source_files WHERE source_id=?1)),
                value, previous IS NULL, next IS NOT NULL
         FROM (SELECT *, lead(source_time_us) OVER (PARTITION BY field_id ORDER BY source_time_us, source_sequence) AS next
               FROM changes)
         ORDER BY name, source_time_us",
    )?;
    let mut rows = flags.query([source])?;
    let mut names = std::collections::HashSet::new();
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let (value, first): (bool, bool) = (row.get(3)?, row.get(4)?);
        let brownout = name.ends_with("/BrownedOut");
        // A device that hasn't connected yet was not lost.
        if (brownout && value) || (!brownout && !value && !first) {
            writer.add(Problem {
                device: (!brownout).then_some(&name),
                kind: if brownout { "brownout" } else { "disconnected" },
                signal: &name,
                span: (row.get(1)?, row.get(2)?),
                samples: None,
                returned: row.get(5)?,
                restarted: false,
            })?;
        }
        names.insert(name);
    }
    Ok(names.len())
}

/// Fill devices for recordings imported before they were checked, then name them by session.
pub(super) fn fill_missing(conn: &Connection) -> Result<()> {
    let sessions = conn
        .prepare(
            "SELECT DISTINCT session_id FROM alignments ANTI JOIN telemetry.device_scans USING(source_id)",
        )?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<duckdb::Result<Vec<_>>>()?;
    let sources = conn
        .prepare(
            "SELECT source_id FROM source_files ANTI JOIN telemetry.device_scans USING(source_id)",
        )?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<duckdb::Result<Vec<_>>>()?;
    for source in sources {
        insert(conn, &source)?;
    }
    for session in sessions {
        device_names::refresh(conn, &session)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
