//! Read frames from operator-supplied videos and downloaded match recordings.
use super::*;
pub(super) mod pull;
pub(super) mod sheet;
use crate::core::store::{MatchClock, scouting::valid_key};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    process::{Command, Stdio},
    time::Instant,
};

/// FFmpeg processes that may read frames at once.
pub const DECODERS: usize = 2;
const DECODE_LIMIT: Duration = Duration::from_secs(20);
const MAX_IMAGE_BYTES: usize = 3_000_000;

/// Times in the match, or in one robot log that is linked to a match.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameRequest {
    match_key: Option<String>,
    match_times_us: Option<Vec<i64>>,
    source_id: Option<String>,
    log_times_us: Option<Vec<i64>>,
}

/// The match and its requested times, with the log clock they came from.
type Moments = (String, Vec<i64>, Option<MatchClock>);

async fn moments(app: &App, request: FrameRequest) -> Result<Moments> {
    match request {
        FrameRequest {
            match_key: Some(key),
            match_times_us: Some(times),
            source_id: None,
            log_times_us: None,
        } => Ok((key, times, None)),
        FrameRequest {
            match_key: None,
            match_times_us: None,
            source_id: Some(source),
            log_times_us: Some(times),
        } => {
            let link = app.read(move |r| r.match_clock(&source)).await?;
            let times = times.iter().map(|&t| link.match_time(t)).collect();
            Ok((link.match_key.clone(), times, Some(link)))
        }
        _ => Err(Error::new(
            "invalid_arguments",
            "Use match_key with match_times_us, or source_id with log_times_us.",
        )),
    }
}

/// Adds the log time next to each match time of a frame.
fn add_log_times(link: &MatchClock, item: &mut Value) {
    for (time, log_time) in [
        ("requested_us", "requested_log_us"),
        ("actual_us", "actual_log_us"),
    ] {
        if let Some(us) = item[time].as_i64() {
            item[log_time] = json!(link.source_time(us));
        }
    }
}

/// Adds how far the log and video times can be trusted to agree.
fn add_link_quality(link: &MatchClock, item: &mut Value) {
    item["match_error_us"] = json!(link.match_error_us);
    item["match_problem"] = json!(link.match_problem);
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Span {
    match_start_us: i64,
    match_stop_us: i64,
    video_start_us: i64,
}

pub async fn handle(State(app): State<App>, req: Request) -> Response {
    let bytes = match body(req, 2048).await {
        Ok(bytes) => bytes,
        Err(r) => return r,
    };
    match parse(&bytes) {
        Ok(request) => reply(get(&app, request).await),
        Err(e) => reply::<()>(Err(e)),
    }
}

pub async fn get(app: &App, request: FrameRequest) -> Result<Vec<Value>> {
    let (match_key, times, link) = moments(app, request).await?;
    if !valid_key(&match_key) || !(1..=6).contains(&times.len()) {
        return Err(Error::new(
            "invalid_arguments",
            "Choose a match and one to six timestamps.",
        ));
    }
    // Decoding never uses the database, so it must not hold a query slot.
    let permit = acquire(&app.frame_slots).await?;
    let path = app.videos.join(&match_key);
    blocking(move || {
        let _permit = permit;
        let recording = Recording::open(&path)?;
        let dir = tempfile::tempdir()?;
        let deadline = Instant::now() + DECODE_LIMIT;
        let mut budget = MAX_IMAGE_BYTES;
        let mut results = Vec::new();
        for time in times {
            let (mut item, picture) = recording.frame(dir.path(), time, None, deadline)?;
            item["match_key"] = json!(match_key);
            if let Some(link) = &link {
                add_log_times(link, &mut item);
                add_link_quality(link, &mut item);
            }
            if let Some(bytes) = picture {
                budget = budget
                    .checked_sub(bytes.len())
                    .ok_or_else(|| Error::new("too_large", "Request fewer frames."))?;
                item["jpeg_base64"] = json!(STANDARD.encode(bytes));
            }
            results.push(item);
        }
        Ok(results)
    })
    .await
}

/// An MP4 and the match intervals it covers, in order.
struct Recording {
    mp4: PathBuf,
    spans: Vec<Span>,
}

impl Recording {
    /// `path` is the match key inside the video directory, without an extension.
    fn open(path: &Path) -> Result<Self> {
        let missing = || {
            Error::new(
                "video_not_available",
                "Use Pull video under Import logs or add the MP4 and its timing file on the server.",
            )
        };
        let file = fs::File::open(path.with_extension("json")).map_err(|_| missing())?;
        let spans: Vec<Span> = serde_json::from_reader(file.take(64 * 1024))
            .map_err(|_| Error::new("unaligned", "Check the video timing file."))?;
        let mp4 = path.with_extension("mp4");
        if !mp4.is_file() {
            return Err(missing());
        }
        if spans.is_empty()
            || spans
                .windows(2)
                .any(|p| p[0].match_stop_us > p[1].match_start_us)
            || spans.iter().any(|s| {
                s.match_start_us >= s.match_stop_us
                    || s.video_start_us < 0
                    || s.match_stop_us
                        .checked_sub(s.match_start_us)
                        .and_then(|d| s.video_start_us.checked_add(d))
                        .is_none()
            })
        {
            return Err(Error::new(
                "unaligned",
                "Check video timing ranges for overlaps or invalid times.",
            ));
        }
        Ok(Self { mp4, spans })
    }

    /// Returns the frame's times, or the reason there is no picture for them.
    fn frame(
        &self,
        dir: &Path,
        time: i64,
        tile: Option<(usize, usize)>,
        deadline: Instant,
    ) -> Result<(Value, Option<Vec<u8>>)> {
        let Some(span) = self
            .spans
            .iter()
            .find(|s| (s.match_start_us..s.match_stop_us).contains(&time))
        else {
            return Ok((json!({"requested_us":time,"error":"gap"}), None));
        };
        let target = span.video_start_us + (time - span.match_start_us);
        Ok(match decode(&self.mp4, dir, target, tile, deadline)? {
            Some((pts, bytes))
                if pts >= target
                    && pts - target <= 50_000
                    && pts - target < span.match_stop_us - time =>
            {
                let actual = time + (pts - target);
                (
                    json!({"requested_us":time,"actual_us":actual,"video_time_us":pts}),
                    Some(bytes),
                )
            }
            _ => (
                json!({"requested_us":time,"error":"no_frame_within_tolerance"}),
                None,
            ),
        })
    }
}

/// Match time ranges with usable video, as `[start, exclusive stop]` pairs by match key.
pub fn coverage(videos: &Path) -> Result<BTreeMap<String, Vec<[i64; 2]>>> {
    let entries = match fs::read_dir(videos) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e.into()),
    };
    let mut matches = BTreeMap::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let Some(key) = path.file_stem().and_then(|k| k.to_str()) else {
            continue;
        };
        // One unusable recording must not hide the others.
        if valid_key(key)
            && let Ok(recording) = Recording::open(&path)
        {
            let ranges = recording
                .spans
                .iter()
                .map(|s| [s.match_start_us, s.match_stop_us])
                .collect();
            matches.insert(key.to_owned(), ranges);
        }
    }
    Ok(matches)
}

// Input seeking rounds to stream ticks. Trim again in microseconds before
// selecting one frame, keeping timestamps relative to the start of the file.
// A tile size returns raw RGB padded to exactly that size instead of a JPEG.
fn decode(
    path: &Path,
    dir: &Path,
    target: i64,
    tile: Option<(usize, usize)>,
    deadline: Instant,
) -> Result<Option<(i64, Vec<u8>)>> {
    let log = dir.join("pts");
    let out = dir.join("frame");
    let (scale, format) = match tile {
        None => (
            "scale=1280:720:force_original_aspect_ratio=decrease:force_divisible_by=2".into(),
            "mjpeg",
        ),
        Some((w, h)) => (
            format!(
                "scale={w}:{h}:force_original_aspect_ratio=decrease,\
                 pad={w}:{h}:-1:-1,setsar=1,format=rgb24"
            ),
            "rawvideo",
        ),
    };
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-hide_banner",
        "-nostdin",
        "-nostats",
        "-y",
        "-ss",
        &format!("{}.{:06}", target / 1_000_000, target % 1_000_000),
        "-copyts",
        "-start_at_zero",
        "-protocol_whitelist",
        "file",
        "-threads",
        "2",
        "-f",
        "mov",
        "-i",
    ])
    .arg(path)
    .args([
        "-map",
        "0:v:0",
        "-vf",
        &format!("settb=AVTB,trim=start_pts={target},showinfo,{scale}"),
        "-frames:v",
        "1",
        "-threads",
        "1",
        "-f",
        format,
    ])
    .arg(&out)
    .stderr(fs::File::create(&log)?);
    run(cmd, deadline)?;
    let mut bytes = Vec::new();
    fs::File::open(log)?
        .take(128 * 1024)
        .read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let Some(pts) = first_frame_us(&text) else {
        return Ok(None);
    };
    let data = fs::read(out)?;
    let whole = match tile {
        None => data.starts_with(&[0xff, 0xd8]),
        Some((w, h)) => data.len() == w * h * 3,
    };
    Ok(whole.then_some((pts, data)))
}

fn run(mut cmd: Command, deadline: Instant) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd.stdout(Stdio::null()).spawn().map_err(|_| {
        Error::new(
            "decoder_unavailable",
            "Install FFmpeg on the server to read video frames.",
        )
    })?;
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(Error::new(
                    "decode",
                    "Could not read the video. Check the MP4 and its timing.",
                ))
            };
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::new(
                "timeout",
                "Video decoding timed out. Request fewer frames.",
            ));
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

// Older FFmpeg versions print pts_time with six significant digits. Use the exact tick count.
fn first_frame_us(log: &str) -> Option<i64> {
    let mut lines = log.lines().filter(|l| l.starts_with("[Parsed_showinfo_"));
    let (num, den) = lines
        .find_map(|l| l.split_once("config in time_base: "))?
        .1
        .split_once(',')?
        .0
        .split_once('/')?;
    let (num, den) = (num.parse::<i128>().ok()?, den.parse::<i128>().ok()?);
    let ticks = lines
        .find_map(|l| l.split_once(" pts:"))?
        .1
        .split_whitespace()
        .next()?
        .parse::<i128>()
        .ok()?;
    if num <= 0 || den <= 0 {
        return None;
    }
    let us = ticks.checked_mul(num)?.checked_mul(1_000_000)?;
    us.checked_add(den / 2)?.div_euclid(den).try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires FFmpeg on PATH"]
    fn frame_seek_respects_microseconds_between_stream_ticks() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("ticks.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x48:rate=30",
                "-frames:v",
                "3",
                "-threads",
                "1",
                "-c:v",
                "mpeg4",
                "-video_track_timescale",
                "15360",
            ])
            .arg(&video)
            .status()
            .unwrap();
        assert!(status.success());

        // Both requests seek to tick 512. Only the first can use that frame.
        let deadline = Instant::now() + Duration::from_secs(20);
        for (target, expected) in [(33_333, 33_333), (33_334, 66_667)] {
            let (pts, _) = decode(&video, dir.path(), target, None, deadline)
                .unwrap()
                .unwrap();
            assert_eq!(pts, expected);
        }
    }

    #[test]
    fn frame_time_keeps_microseconds() {
        // FFmpeg 6.1 output for a 30 fps MP4.
        let log = "\
[Parsed_showinfo_0 @ 0000021808cc1540] config in time_base: 1/15360, frame_rate: 30/1
[Parsed_showinfo_0 @ 0000021808cc1540] config out time_base: 0/0, frame_rate: 0/0
[Parsed_showinfo_0 @ 0000021808cc1540] n:   0 pts:1895936 pts_time:123.433 duration:    512
[Parsed_showinfo_0 @ 0000021808cc1540] n:   1 pts:1896448 pts_time:123.467 duration:    512
";
        assert_eq!(first_frame_us(log), Some(123_433_333));
        // Small tick counts are padded.
        let padded = log.replace("pts:1895936", "pts:    512");
        assert_eq!(first_frame_us(&padded), Some(33_333));
        // Never report the time of a later frame.
        let unknown = log.replace("pts:1895936", "pts: NOPTS");
        assert_eq!(first_frame_us(&unknown), None);
        assert_eq!(first_frame_us(""), None);
    }
}
