//! One pair of FRC Vision Scout files per match. Never extract archive paths.
use super::*;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Cursor};

mod missing;
pub(super) use missing::named_match;

pub(super) const MAX_FILE: usize = 16 * 1024 * 1024;

fn invalid() -> Error {
    Error::new(
        "invalid_scouting",
        "Expected matching FRC Vision Scout meta.json and frames.json files.",
    )
}

pub fn valid_key(key: &str) -> bool {
    key.len() <= 80
        && key.split_once('_').is_some_and(|(event, game)| {
            event.len() > 4
                && !game.is_empty()
                && event.bytes().take(4).all(|b| b.is_ascii_digit())
                && event
                    .bytes()
                    .chain(game.bytes())
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pull {
    provider: String,
    match_key: String,
    #[serde(default)]
    only_missing: bool,
}

// The provider uploads both files within seconds, and its CDN caches each one separately.
// Refetching can return the same stale copy, so compare when the origin stored them.
fn published_together(meta: &str, frames: &str) -> bool {
    let time = |s| chrono::DateTime::parse_from_rfc2822(s).ok();
    time(meta)
        .zip(time(frames))
        .is_some_and(|(a, b)| (a - b).num_seconds().abs() <= 30)
}

pub struct Pair {
    pub(super) meta: String,
    pub(super) frames: String,
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into()
}

fn download(agent: &ureq::Agent, path: &str) -> Result<(String, String)> {
    let mut response = agent
        .get(format!("https://frcscout.app/data/{path}"))
        .header(
            "User-Agent",
            concat!("HawkLogServer/", env!("CARGO_PKG_VERSION")),
        )
        .call()
        .map_err(|e| match e {
            ureq::Error::StatusCode(404) => {
                Error::new("not_found", "No scouting data published for this match.")
            }
            _ => Error::new(
                "download_failed",
                "Could not reach FRC Vision Scout. Try again or upload a ZIP.",
            ),
        })?;
    if !response.status().is_success() {
        return Err(invalid());
    }
    let modified = response
        .headers()
        .get("last-modified")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_FILE as u64)
        .read_to_vec()
        .map_err(|_| invalid())?;
    let text = String::from_utf8(bytes).map_err(|_| invalid())?;
    Ok((text, modified))
}

impl Pull {
    pub fn fetch(&self) -> Result<Pair> {
        let key = self.match_key.as_str();
        if self.provider != "frcscout" || !valid_key(key) {
            return Err(Error::new(
                "invalid_match",
                "Enter an FRC Vision Scout match key such as 2026new_qm33.",
            ));
        }
        let agent = agent();
        let (meta, meta_modified) = download(&agent, &format!("{key}/meta.json"))?;
        let (frames, frames_modified) = download(&agent, &format!("{key}/frames.json"))?;
        if serde_json::from_str::<Value>(&meta).map_err(|_| invalid())?["id"] != key {
            return Err(invalid());
        }
        if !published_together(&meta_modified, &frames_modified) {
            return Err(Error::new(
                "download_failed",
                "Could not confirm that the match files belong together. Try again in 5 minutes or upload a ZIP.",
            ));
        }
        Ok(Pair { meta, frames })
    }

    pub fn import(self, db: &mut Store, pair: Pair) -> Result<Value> {
        // Another browser or ZIP import may have filled this gap during the download.
        if self.only_missing
            && let Some(hash) = db
                .conn
                .query_row(
                    "SELECT sha256 FROM scout_matches WHERE match_key=?",
                    [&self.match_key],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
        {
            return Ok(json!({"status":"unchanged","match_key":self.match_key,"sha256":hash}));
        }
        db.import_scout(pair, false)
    }
}

impl Pair {
    pub(crate) fn new(meta: String, frames: String) -> Self {
        Self { meta, frames }
    }
    pub(super) fn hash(&self) -> String {
        let mut hash = Sha256::new();
        hash.update((self.meta.len() as u64).to_be_bytes());
        hash.update(self.meta.as_bytes());
        hash.update(self.frames.as_bytes());
        format!("{:x}", hash.finalize())
    }
}

impl Store {
    pub fn scout_zip(&mut self, bytes: &[u8]) -> Result<Vec<Value>> {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| invalid())?;
        if archive.len() > 2048 {
            return Err(invalid());
        }
        // Indexed reads expose only one entry for each name.
        if archive.has_duplicate_names() {
            return Err(Error::new(
                "invalid_scouting",
                "The ZIP contains duplicate paths. Keep one file at each path and upload it again.",
            ));
        }
        let mut groups = BTreeMap::<String, [Option<usize>; 2]>::new();
        let mut total = 0u64;
        for i in 0..archive.len() {
            let entry = archive.by_index(i).map_err(|_| invalid())?;
            let path = entry.enclosed_name().ok_or_else(invalid)?;
            let side = match path.file_name().and_then(|n| n.to_str()) {
                Some("meta.json") => 0,
                Some("frames.json") => 1,
                _ => continue,
            };
            total = total.saturating_add(entry.size());
            if total > 1024 * 1024 * 1024 || entry.size() > MAX_FILE as u64 {
                return Err(invalid());
            }
            let parent = path.parent().and_then(Path::to_str).ok_or_else(invalid)?;
            if groups.entry(parent.to_owned()).or_default()[side]
                .replace(i)
                .is_some()
            {
                return Err(invalid());
            }
        }
        if groups.is_empty() {
            return Err(invalid());
        }
        let mut read = |i: Option<usize>| -> Result<String> {
            let file = archive
                .by_index(i.ok_or_else(invalid)?)
                .map_err(|_| invalid())?;
            let expected = file.size();
            let mut text = String::new();
            file.take(MAX_FILE as u64 + 1)
                .read_to_string(&mut text)
                .map_err(|_| invalid())?;
            if text.len() as u64 != expected {
                return Err(invalid());
            }
            Ok(text)
        };
        let mut results = Vec::new();
        for (folder, [a, b]) in groups {
            let pair = read(a).and_then(|meta| Ok(Pair::new(meta, read(b)?)));
            match pair.and_then(|p| self.import_scout(p, false)) {
                Ok(row) => results.push(row),
                Err(e) if e.code == "invalid_scouting" => {
                    results.push(json!({"folder":folder,"status":"failed","error":e.message}))
                }
                Err(e) => return Err(e),
            }
        }
        Ok(results)
    }

    pub fn reprocess_scout(&mut self, hash: &str) -> Result<Option<Value>> {
        let pair = self
            .conn
            .query_row(
                "SELECT meta_json,frames_json FROM scouting_exports WHERE sha256=?",
                [hash],
                |r| Ok(Pair::new(r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        pair.map(|p| {
            if p.hash() != hash {
                return Err(invalid());
            }
            self.import_scout(p, true)
        })
        .transpose()
    }

    pub fn import_scout(&mut self, pair: Pair, rebuild: bool) -> Result<Value> {
        let hash = pair.hash();
        let tx = self.conn.transaction()?;
        if !rebuild
            && let Some(key) = tx
                .query_row(
                    "SELECT match_key FROM scouting_exports WHERE sha256=?",
                    [&hash],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
        {
            return Ok(json!({"status":"unchanged","match_key":key,"sha256":hash}));
        }
        let m: Value = serde_json::from_str(&pair.meta).map_err(|_| invalid())?;
        let f: Value = serde_json::from_str(&pair.frames).map_err(|_| invalid())?;
        let key = m["id"]
            .as_str()
            .filter(|k| valid_key(k))
            .ok_or_else(invalid)?;
        let exported =
            chrono::DateTime::parse_from_rfc3339(m["exported_at"].as_str().ok_or_else(invalid)?)
                .map_err(|_| invalid())?
                .to_utc()
                .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        let count = m["frames"]
            .as_i64()
            .filter(|n| (1..=100_000).contains(n))
            .ok_or_else(invalid)?;
        if f["id"] != key || f["frames"] != count || f["fps"] != m["fps"] {
            return Err(invalid());
        }
        if rebuild {
            for table in [
                "scouting_tracks",
                "scouting_events",
                "scouting_teams",
                "scouting_clock",
                "scouting_timing",
            ] {
                tx.execute(&format!("DELETE FROM {table} WHERE sha256=?"), [&hash])?;
            }
        } else {
            tx.execute(
                "INSERT INTO scouting_exports VALUES(?,?,?,?,?)",
                params![hash, key, exported, pair.meta, pair.frames],
            )?;
        }
        project(&tx, &hash, &m, &f, count)?;
        project_clock(&tx, &hash, &m, &f, count)?;
        match_link::recompute_match(&tx, key, &hash)?;
        tx.execute_batch("UPDATE server_state SET revision=revision+1")?;
        let active: bool = tx.query_row(
            "SELECT sha256=? FROM scout_matches WHERE match_key=?",
            params![hash, key],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(
            json!({"status":if rebuild{"reprocessed"}else{"imported"},"match_key":key,"sha256":hash,"active":active}),
        )
    }
}

impl Reader {
    pub fn video_metadata(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT meta_json FROM scout_matches JOIN scouting_exports USING (sha256)
             WHERE scout_matches.match_key=?",
                [key],
                |r| r.get(0),
            )
            .optional()?)
    }
}

pub fn fetch_video_metadata(key: &str) -> Result<String> {
    if !valid_key(key) {
        return Err(invalid());
    }
    download(&agent(), &format!("{key}/meta.json"))
        .map(|(text, _)| text)
        .map_err(|e| match e.code.as_str() {
            "download_failed" => Error::new("video_network", "Could not reach FRC Vision Scout."),
            _ => e,
        })
}

pub fn frame_rate(m: &Value) -> Result<f64> {
    let rate = match (m["fps_num"].as_f64(), m["fps_den"].as_f64()) {
        (Some(n), Some(d)) => n / d,
        _ => m["fps"].as_f64().ok_or_else(invalid)?,
    };
    if !(1.0..=240.0).contains(&rate) {
        return Err(invalid());
    }
    Ok(rate)
}

pub fn has_clock_breaks(m: &Value) -> bool {
    [
        &m["clock_gaps"],
        &m["broadcast_stalls"]["cuts"],
        &m["match_window"]["cuts"],
    ]
    .iter()
    .any(|v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()))
}

/// Match time of an analysis frame. Never interpolate through known cuts or missing footage.
fn match_clock(m: &Value, count: i64) -> Result<impl Fn(i64) -> Option<i64>> {
    let rate = frame_rate(m)?;
    let start = m["events"]["match_start"]
        .as_i64()
        .filter(|s| (0..count).contains(s) && !has_clock_breaks(m));
    Ok(move |frame| start.map(|s| ((frame - s) as f64 * 1e6 / rate).round() as i64))
}

fn project_clock(conn: &Connection, hash: &str, m: &Value, f: &Value, count: i64) -> Result<()> {
    let time = match_clock(m, count)?;
    let event = |name: &str| m["events"][name].as_i64();
    conn.execute(
        "INSERT INTO scouting_timing VALUES (?,?,?,?,?,?,?,?,?)",
        params![
            hash,
            frame_rate(m)?,
            m["fps_source"].as_str(),
            event("match_start"),
            event("auto_end"),
            event("teleop_start"),
            event("match_end"),
            m["tba"]["time"].as_i64().and_then(event::epoch_us),
            has_clock_breaks(m)
        ],
    )?;
    // Some exports have no timer. Links then use robot speed instead.
    let mut clock = conn.appender("scouting_clock")?;
    for change in f["overlay"]["timer_s"].as_array().into_iter().flatten() {
        if let Some(frame) = change[0].as_i64().filter(|v| (0..=count).contains(v)) {
            let shown = change[1].as_i64().and_then(|s| i32::try_from(s).ok());
            clock.append_row(params![hash, frame, time(frame), shown])?;
        }
    }
    clock.flush()?;
    Ok(())
}

/// Read one export at a time. Together, their JSON can exceed the memory limit.
pub(super) fn fill_clocks(conn: &Connection) -> Result<()> {
    let hashes = conn
        .prepare("SELECT sha256 FROM scouting_exports ANTI JOIN scouting_timing USING(sha256)")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<duckdb::Result<Vec<_>>>()?;
    for hash in hashes {
        let (meta, frames): (String, String) = conn.query_row(
            "SELECT meta_json, frames_json FROM scouting_exports WHERE sha256=?",
            [&hash],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let m: Value = serde_json::from_str(&meta).map_err(|_| invalid())?;
        let f: Value = serde_json::from_str(&frames).map_err(|_| invalid())?;
        let count = m["frames"].as_i64().ok_or_else(invalid)?;
        project_clock(conn, &hash, &m, &f, count)?;
    }
    Ok(())
}

// Preserve the original frame indices.
fn project(conn: &Connection, hash: &str, m: &Value, f: &Value, count: i64) -> Result<()> {
    let time = match_clock(m, count)?;
    let summaries = m["tables"]["scouting_summary"]
        .as_array()
        .ok_or_else(invalid)?;
    let tracks = f["tracks"].as_object().ok_or_else(invalid)?;
    let first = f["tracks_f0"]
        .as_i64()
        .filter(|v| (0..count).contains(v))
        .ok_or_else(invalid)?;
    if summaries.is_empty() || summaries.len() > 6 || tracks.len() > 6 {
        return Err(invalid());
    }
    let mut teams = conn.appender("scouting_teams")?;
    let mut seen = std::collections::HashSet::new();
    for row in summaries {
        let slot = row["slot"].as_str().ok_or_else(invalid)?;
        if !matches!(slot, "R1" | "R2" | "R3" | "B1" | "B2" | "B3") || !seen.insert(slot) {
            return Err(invalid());
        }
        let team = row["team"]
            .as_i64()
            .or_else(|| row["team"].as_str()?.parse().ok());
        if team.is_some_and(|t| i32::try_from(t).is_err()) {
            return Err(invalid());
        }
        let withheld = row["withheld"].as_bool().unwrap_or(false);
        let metric = |name: &str| row[name].as_f64().filter(|_| !withheld);
        teams.append_row(params![
            hash,
            slot,
            team,
            row["alliance"].as_str(),
            withheld,
            metric("total_fuel_est"),
            metric("total_fuel_low"),
            metric("total_fuel_high"),
            metric("distance_m"),
            metric("detected_frac"),
            row["confidence"].as_str(),
            row.to_string()
        ])?;
    }
    teams.flush()?;
    let mut points = conn.appender("scouting_tracks")?;
    for (slot, t) in tracks {
        let x = t["x"].as_array().ok_or_else(invalid)?;
        if !seen.contains(slot.as_str())
            || first + x.len() as i64 > count
            || t["y"].as_array().map(Vec::len) != Some(x.len())
        {
            return Err(invalid());
        }
        let status = t["status"].as_str().unwrap_or_default();
        let ids = t["id_ok"].as_str().unwrap_or_default().as_bytes();
        for (i, v) in x.iter().enumerate() {
            let frame = first + i as i64;
            let id_ok = match ids.get(i) {
                Some(b'1') => Some(true),
                Some(b'0') => Some(false),
                _ => None,
            };
            points.append_row(params![
                hash,
                slot,
                frame,
                time(frame),
                v.as_f64(),
                t["y"][i].as_f64(),
                t["sp"][i].as_f64(),
                status.get(i..i + 1),
                id_ok
            ])?;
        }
    }
    points.flush()?;
    if let Some(launches) = f.get("launches") {
        let rows = launches["rows"].as_array().ok_or_else(invalid)?;
        let fields = launches["fields"].as_array().ok_or_else(invalid)?;
        if rows.len() > 100_000
            || fields.len() > 128
            || fields
                .iter()
                .any(|v| v.as_str().is_none_or(|s| s.len() > 128))
        {
            return Err(invalid());
        }
        let names = fields
            .iter()
            .map(|v| v.as_str().ok_or_else(invalid))
            .collect::<Result<Vec<_>>>()?;
        let mut events = conn.appender("scouting_events")?;
        for (i, row) in rows.iter().enumerate() {
            let values = row
                .as_array()
                .filter(|r| r.len() == names.len())
                .ok_or_else(invalid)?;
            let get = |name: &str| {
                names
                    .iter()
                    .position(|&n| n == name)
                    .map_or(&Value::Null, |j| &values[j])
            };
            let frame = get("launch_frame")
                .as_i64()
                .filter(|v| (0..count).contains(v))
                .ok_or_else(invalid)?;
            let details = names
                .iter()
                .copied()
                .zip(values)
                .collect::<BTreeMap<_, _>>();
            events.append_row(params![
                hash,
                i as i32,
                get("slot").as_str(),
                frame,
                time(frame),
                get("target").as_str(),
                get("conf").as_f64(),
                serde_json::to_string(&details).map_err(|_| invalid())?
            ])?;
        }
        events.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_scouting_files_from_different_exports() {
        // Last-Modified values served for 2026new_qm34.
        let meta = "Thu, 24 Dec 2026 15:24:08 GMT";
        assert!(published_together(meta, "Thu, 24 Dec 2026 15:24:09 GMT"));
        assert!(!published_together(meta, "Thu, 24 Dec 2026 15:29:08 GMT"));
        assert!(!published_together("Wed, 23 Dec 2026 15:24:08 GMT", meta));
        assert!(!published_together(meta, ""));
    }
}
