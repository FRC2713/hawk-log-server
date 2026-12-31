//! Download one video-only stream at a time. The browser drives the bulk queue.
use super::*;
use crate::core::store::scouting;

const MAX_BYTES: u64 = 256 * 1024 * 1024;
const RESERVE: u64 = 1024 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoRequest {
    match_key: String,
}

pub async fn missing(State(app): State<App>, req: Request) -> Response {
    if let Err(response) = body(req, 0).await {
        return response;
    }
    let (keys, unidentified) = match app.read(|r| r.video_matches()).await {
        Ok(data) => data,
        Err(e) => return reply::<()>(Err(e)),
    };
    reply(
        blocking(move || {
            let total = keys.len();
            let available: Vec<_> = keys
                .into_iter()
                .filter(|k| !installed(&app.videos.join(k)))
                .collect();
            Ok(
                json!({"covered":total - available.len(), "available":available,
                  "unidentified_sessions":unidentified}),
            )
        })
        .await,
    )
}

pub async fn handle(State(app): State<App>, req: Request) -> Response {
    let bytes = match body(req, 1024).await {
        Ok(bytes) => bytes,
        Err(r) => return r,
    };
    match parse(&bytes) {
        Ok(request) => reply(pull(&app, request).await),
        Err(e) => reply::<()>(Err(e)),
    }
}

fn installed(path: &Path) -> bool {
    path.with_extension("mp4").is_file() && path.with_extension("json").is_file()
}

pub async fn pull(app: &App, request: VideoRequest) -> Result<Value> {
    let key = request.match_key;
    if !scouting::valid_key(&key) {
        return Err(Error::new(
            "invalid_arguments",
            "Enter a match key such as 2026new_qm33.",
        ));
    }
    let permit = app
        .video_pull
        .clone()
        .try_acquire_owned()
        .map_err(|_| busy())?;
    let dir = app.videos.clone();
    let lookup = key.clone();
    let metadata = app.read(move |r| r.video_metadata(&lookup)).await?;
    blocking(move || {
        let _permit = permit;
        let path = dir.join(&key);
        if installed(&path) {
            return Ok(json!({"match_key":key,"status":"unchanged"}));
        }
        if path.with_extension("mp4").try_exists()? || path.with_extension("json").try_exists()? {
            return Err(Error::new(
                "incomplete_video",
                "Only one video file is present. Check the MP4 and timing file on the server.",
            ));
        }
        // A logged match need not have its scouting measurements imported yet.
        let text = match metadata {
            Some(text) => text,
            None => scouting::fetch_video_metadata(&key)?,
        };
        let meta: Value = serde_json::from_str(&text).map_err(|_| unaligned())?;
        let id = video_id(&meta, &key)?;
        let spans = timing(&meta)?;
        fs::create_dir_all(&dir)?;
        if fs2::available_space(&dir)? < MAX_BYTES + RESERVE {
            return Err(Error::new(
                "disk_full",
                "Free at least 1.25 GiB on the video drive and try again.",
            ));
        }
        let staging = tempfile::tempdir_in(&dir)?;
        let file = staging.path().join("clip.mp4");
        download(id, staging.path(), &file)?;
        let size = fs::metadata(&file)?.len();
        verify(&file, staging.path(), &spans)?;
        publish(&file, &path, &spans)?;
        Ok(json!({"match_key":key,"status":"imported","bytes":size,"spans":spans.len()}))
    })
    .await
}

fn video_id<'a>(meta: &'a Value, key: &str) -> Result<&'a str> {
    if meta["id"] != key {
        return Err(Error::new(
            "invalid_match",
            "The scouting data belongs to another match.",
        ));
    }
    meta["youtube"]["id"]
        .as_str()
        .filter(|id| {
            id.len() == 11
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        })
        .ok_or_else(|| Error::new("not_found", "No YouTube video is listed for this match."))
}

fn unaligned() -> Error {
    Error::new(
        "unaligned",
        "Could not verify the video timing. Supply a recording and measured timing file on the server.",
    )
}

fn timing(meta: &Value) -> Result<Vec<Span>> {
    if scouting::has_clock_breaks(meta) {
        return Err(unaligned());
    }
    let fps = scouting::frame_rate(meta).map_err(|_| unaligned())?;
    let start = meta["events"]["match_start"]
        .as_i64()
        .ok_or_else(unaligned)?;
    let stop = meta["events"]["match_end"].as_i64().ok_or_else(unaligned)?;
    let count = meta["frames"].as_i64().ok_or_else(unaligned)?;
    let offset = match &meta["youtube"]["offset_s"] {
        Value::Null => 0.0,
        v => v.as_f64().ok_or_else(unaligned)?,
    };
    if start < 0
        || stop <= start
        || stop > count
        || count > 100_000
        || !(0.0..=600.0).contains(&(offset + start as f64 / fps))
        || offset + stop as f64 / fps > 600.0
    {
        return Err(unaligned());
    }
    // A freeze followed by a jump loses pictures but no elapsed match time.
    let mut gaps: Vec<[i64; 2]> = match &meta["broadcast_stalls"]["unseen"] {
        Value::Null => Vec::new(),
        v => serde_json::from_value(v.clone()).map_err(|_| unaligned())?,
    };
    gaps.sort_unstable();
    let elapsed = |frame: i64| ((frame - start) as f64 * 1e6 / fps).round() as i64;
    let origin = ((offset + start as f64 / fps) * 1e6).round() as i64;
    let mut spans = Vec::new();
    let mut first = start;
    for [a, b] in gaps.into_iter().chain([[stop, stop]]) {
        if b < a {
            return Err(unaligned());
        }
        if first < a.min(stop) {
            spans.push(Span {
                match_start_us: elapsed(first),
                match_stop_us: elapsed(a.min(stop)),
                video_start_us: origin + elapsed(first),
            });
        }
        first = first.max(b);
    }
    if spans.is_empty() || spans.len() > 512 {
        return Err(unaligned());
    }
    Ok(spans)
}

fn download(id: &str, dir: &Path, file: &Path) -> Result<()> {
    let mut cmd = Command::new("yt-dlp");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    // No arbitrary URLs, local configuration, plugins, audio or playlist expansion.
    let mut child = cmd
        .current_dir(dir)
        .args([
            "--ignore-config",
            "--no-plugin-dirs",
            "--no-cache-dir",
            "--no-playlist",
            "--no-part",
            "--no-progress",
            "--fixup",
            "never",
            "--socket-timeout",
            "15",
            "--retries",
            "1",
            "--max-filesize",
            &MAX_BYTES.to_string(),
            "--match-filters",
            "!is_live & duration <= 600",
            "--format",
            "bv[ext=mp4][height<=720][protocol=https]",
            "--output",
            "clip.mp4",
            "--",
        ])
        .arg(format!("https://www.youtube.com/watch?v={id}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| {
            Error::new(
                "downloader_unavailable",
                "Install yt-dlp on the server and check its PATH.",
            )
        })?;
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let done = child.try_wait()?;
        let size = fs::metadata(file).map_or(0, |m| m.len());
        if size > MAX_BYTES || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::new(
                "download_failed",
                "Video exceeded 256 MiB or took over three minutes. Supply a local recording.",
            ));
        }
        if let Some(status) = done {
            if status.success() && size > 0 {
                return Ok(());
            }
            return Err(Error::new(
                "download_failed",
                "Could not download the video. Check YouTube availability and update yt-dlp on the server.",
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn verify(file: &Path, dir: &Path, spans: &[Span]) -> Result<()> {
    let first = spans[0].video_start_us;
    let last = spans.last().ok_or_else(unaligned)?;
    let end = last.video_start_us + (last.match_stop_us - last.match_start_us);
    let deadline = Instant::now() + Duration::from_secs(20);
    for time in [first, (end - 100_000).max(last.video_start_us)] {
        let (pts, _) = decode(file, dir, time, deadline)?.ok_or_else(unaligned)?;
        if !(time..=time + 50_000).contains(&pts) || pts >= end {
            return Err(unaligned());
        }
    }
    Ok(())
}

fn publish(file: &Path, path: &Path, spans: &[Span]) -> Result<()> {
    let timing = file.with_extension("json");
    fs::write(&timing, serde_json::to_vec(spans).map_err(|_| unaligned())?)?;
    // Staged files are on the destination volume. Linking refuses to replace
    // existing files, including a manual recording added during the download.
    let video = path.with_extension("mp4");
    fs::hard_link(file, &video)?;
    if let Err(e) = fs::hard_link(timing, path.with_extension("json")) {
        fs::remove_file(video)?;
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Value {
        json!({
            "id":"2026new_qm33","youtube":{"id":"Ab-12345_Zx","offset_s":1.25},
            "fps":30,"fps_num":30000,"fps_den":1001,"frames":600,
            "events":{"match_start":30,"match_end":330},
            "broadcast_stalls":{"cuts":[],"unseen":[[100,120],[60,110],[-10,30]]}
        })
    }

    #[test]
    fn video_timing_uses_the_analysis_clock_and_preserves_unseen_intervals() {
        let meta = example();
        let spans = timing(&meta).unwrap();
        assert_eq!(
            json!(spans),
            json!([
                {"match_start_us":0,"match_stop_us":1001000,"video_start_us":2251000},
                {"match_start_us":3003000,"match_stop_us":10010000,"video_start_us":5254000}
            ])
        );
        for (field, value) in [
            ("clock_gaps", json!([[1, 2]])),
            ("broadcast_stalls", json!({"cuts":[[1,2]]})),
            ("broadcast_stalls", json!({"unseen":[[0,330]]})),
            ("match_window", json!({"cuts":[[5,7]]})),
            ("events", json!({"match_start":100,"match_end":99})),
            ("events", json!({"match_start":30})),
            ("youtube", json!({"offset_s":-200})),
        ] {
            let mut bad = meta.clone();
            bad[field] = value;
            assert!(timing(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn video_source_requires_a_matching_key_and_one_youtube_id() {
        let mut meta = example();
        let key = "2026new_qm33";
        assert_eq!(video_id(&meta, key).unwrap(), "Ab-12345_Zx");
        assert!(video_id(&meta, "2026new_qm34").is_err());
        for id in [
            "",
            "https://example.org",
            "abcdefghij/",
            "abcdefghij&",
            "abcdefghij?",
        ] {
            meta["youtube"]["id"] = json!(id);
            assert!(video_id(&meta, key).is_err());
        }
    }

    #[test]
    fn video_publish_never_overwrites_existing_files() {
        let root = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir_in(root.path()).unwrap();
        let file = stage.path().join("clip.mp4");
        fs::write(&file, b"test clip").unwrap();
        let path = root.path().join("2026new_qm33");
        let timing_file = path.with_extension("json");
        let video = path.with_extension("mp4");
        let spans = timing(&example()).unwrap();
        fs::write(&timing_file, b"manual").unwrap();
        assert!(publish(&file, &path, &spans).is_err());
        assert!(!video.exists());
        assert_eq!(fs::read(&timing_file).unwrap(), b"manual");
        fs::remove_file(&timing_file).unwrap();
        publish(&file, &path, &spans).unwrap();
        assert!(installed(&path));
        assert!(publish(&file, &path, &spans).is_err());
        drop(stage);
        assert_eq!(fs::read(video).unwrap(), b"test clip");
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(timing_file).unwrap()).unwrap(),
            json!(spans)
        );
    }
}
