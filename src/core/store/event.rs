//! Resolve the event label and year-prefixed key once per recording, offline.
use super::*;
use chrono::{DateTime, Datelike, NaiveDate, Utc};

fn year(text: &str) -> Option<i32> {
    text.parse().ok().filter(|y| (1992..=2100).contains(y))
}

fn short_code(code: &str) -> bool {
    !matches!(code, "unknown" | "practice" | "none")
        && code.starts_with(|c: char| c.is_ascii_alphabetic())
        && code
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

pub(super) fn valid_key(code: &str) -> bool {
    code.split_at_checked(4)
        .is_some_and(|(prefix, suffix)| year(prefix).is_some() && short_code(suffix))
}

fn filename_year(stem: &str) -> Option<i32> {
    stem.split('_').find_map(|part| {
        let date = match part.len() {
            8 => format!("20{part}"),
            10 => part.to_owned(),
            _ => return None,
        };
        let y = NaiveDate::parse_from_str(&date, "%Y-%m-%d").ok()?.year();
        (1992..=2100).contains(&y).then_some(y)
    })
}

pub(super) fn resolve(
    filename: &str,
    raw: Option<&str>,
    recorded_us: Option<i64>,
    meta: &Metadata,
) -> (Option<String>, Option<String>) {
    let stem = filename.rsplit_once('.').map_or(filename, |(stem, _)| stem);
    let file_event = session::filename_match(stem)
        .map(|(event, _, _)| event)
        .or_else(|| stem.split('_').find(|s| valid_key(&s.to_ascii_lowercase())));
    let raw = raw.map(str::trim).filter(|s| !s.is_empty());
    let label = meta.event.as_deref().or(raw).or(file_event);
    let code = meta.event_code.clone().or_else(|| {
        let token = [raw, file_event, meta.event.as_deref()]
            .into_iter()
            .flatten()
            .map(str::to_ascii_lowercase)
            .find(|s| valid_key(s) || short_code(s))?;
        if valid_key(&token) {
            return Some(token);
        }
        if let Some(file_key) = file_event.map(str::to_ascii_lowercase)
            && valid_key(&file_key)
            && file_key[4..] == token
        {
            return Some(file_key);
        }
        let y = meta
            .date
            .as_deref()
            .and_then(|date| year(date.get(..4)?))
            .or_else(|| meta.season.filter(|y| (1992..=2100).contains(y)))
            .or_else(|| filename_year(stem))
            .or_else(|| clock_year(recorded_us?))?;
        Some(format!("{y}{token}"))
    });
    (label.map(str::to_owned), code)
}

pub(super) fn epoch_us(value: i64) -> Option<i64> {
    let us = match value {
        100_000_000_000_000_000.. => value / 1_000,
        100_000_000_000_000.. => value,
        100_000_000_000.. => value * 1_000,
        _ => value.checked_mul(1_000_000)?,
    };
    let y = DateTime::<Utc>::from_timestamp_micros(us)?.year();
    (1992..=2100).contains(&y).then_some(us)
}

fn clock_year(recorded_us: i64) -> Option<i32> {
    Some(DateTime::<Utc>::from_timestamp_micros(recorded_us)?.year())
}

pub(super) fn store(
    conn: &Connection,
    source: &str,
    filename: &str,
    raw: Option<&str>,
    recorded_us: Option<i64>,
    meta: &Metadata,
) -> Result<()> {
    let (event, code) = resolve(filename, raw, recorded_us, meta);
    conn.execute(
        "INSERT OR REPLACE INTO recordings VALUES (?,?,?,?)",
        params![source, event, code, recorded_us],
    )?;
    Ok(())
}

// Only unindexed files need a clock lookup. Edits reuse the recorded time.
pub(super) fn refresh(conn: &Connection, edited: Option<&str>) -> Result<()> {
    let mut files = conn.prepare(
        "SELECT f.source_id, f.filename, f.raw_event, f.format, h.start_epoch_us - f.start_us, e.recorded_us
         FROM source_files f JOIN alignments a USING(source_id)
         LEFT JOIN recordings e USING(source_id)
         LEFT JOIN hoot_headers h USING(source_id)
         WHERE e.source_id IS NULL OR a.session_id = (SELECT session_id FROM alignments WHERE source_id = ?)"
    )?;
    let mut rows = files.query([edited])?;
    while let Some(r) = rows.next()? {
        let source: String = r.get(0)?;
        let filename: String = r.get(1)?;
        let recorded_us = if edited.is_some() {
            r.get(5)?
        } else if r.get::<_, String>(3)? == "hoot" {
            r.get(4)?
        } else {
            // The roboRIO sets its clock after startup, so the last reading is the best one.
            let last: (Option<i64>, Option<i64>) = conn.query_row(
                "SELECT arg_max(value_bigint, source_time_us), max(source_time_us)
                 FROM telemetry.samples
                 WHERE source_id = ? AND field_id IN (
                    SELECT field_id FROM fields WHERE source_id = ?
                    AND regexp_matches(name, '(^|/)(EpochTimeMicros|[Ss]ystemTime|[Uu]nixTime)$')
                 )",
                params![source, source],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            last.0
                .and_then(epoch_us)
                .zip(last.1)
                .map(|(epoch, time)| epoch - time)
        };
        let raw: Option<String> = r.get(2)?;
        store(
            conn,
            &source,
            &filename,
            raw.as_deref(),
            recorded_us,
            &catalog::read(conn, &source)?,
        )?;
    }
    Ok(())
}
