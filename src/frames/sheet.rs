//! Arrange evenly spaced frames in one labelled image, so an agent can scan
//! an interval before asking for full frames.
use super::*;
use std::ops::Range;

// Each frame decodes forward from the previous keyframe, which can take seconds.
const SHEET_LIMIT: Duration = Duration::from_secs(45);
const SHEET_WIDTH: usize = 1920;
const LABEL_HEIGHT: usize = 36;
const LABEL_SCALE: usize = 4;

/// An interval in the match, or in one robot log that is linked to a match.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SheetRequest {
    match_key: Option<String>,
    match_start_us: Option<i64>,
    match_stop_us: Option<i64>,
    source_id: Option<String>,
    log_start_us: Option<i64>,
    log_stop_us: Option<i64>,
    #[serde(default = "default_count")]
    count: usize,
}

fn default_count() -> usize {
    9
}

/// The match and its interval, with the log clock they came from.
async fn interval(
    app: &App,
    request: SheetRequest,
) -> Result<(String, Range<i64>, Option<MatchClock>)> {
    match request {
        SheetRequest {
            match_key: Some(key),
            match_start_us: Some(start),
            match_stop_us: Some(stop),
            source_id: None,
            log_start_us: None,
            log_stop_us: None,
            ..
        } => Ok((key, start..stop, None)),
        SheetRequest {
            match_key: None,
            match_start_us: None,
            match_stop_us: None,
            source_id: Some(source),
            log_start_us: Some(start),
            log_stop_us: Some(stop),
            ..
        } => {
            let link = app.read(move |r| r.match_clock(&source)).await?;
            let range = link.match_time(start)..link.match_time(stop);
            Ok((link.match_key.clone(), range, Some(link)))
        }
        _ => Err(Error::new(
            "invalid_arguments",
            "Use match_key with match_start_us and match_stop_us, or source_id with log_start_us and log_stop_us.",
        )),
    }
}

pub async fn get(app: &App, request: SheetRequest) -> Result<Value> {
    let count = request.count;
    let (match_key, range, link) = interval(app, request).await?;
    if !valid_key(&match_key) {
        return Err(Error::new("invalid_arguments", "Choose a match."));
    }
    let step = step(&range, count)?;
    let permit = acquire_many(&app.frame_slots, DECODERS as u32).await?;
    let path = app.videos.join(&match_key);
    blocking(move || {
        let _permit = permit;
        let recording = Recording::open(&path)?;
        let deadline = Instant::now() + SHEET_LIMIT;
        let mut sheet = Sheet::new(count);
        let size = (sheet.tile_width, sheet.tile_height);
        let times: Vec<_> = (0..count as i64)
            .map(|tile| range.start + step * tile)
            .collect();
        let mut tiles = Vec::new();
        let mut pictures = 0;
        for (tile, frame) in read(&recording, &times, size, deadline)?
            .into_iter()
            .enumerate()
        {
            let (mut item, picture) = frame;
            item["tile"] = json!(tile);
            if let Some(link) = &link {
                add_log_times(link, &mut item);
            }
            if let (Some(rgb), Some(actual)) = (picture, item["actual_us"].as_i64()) {
                sheet.place(tile, &rgb, &label(actual));
                pictures += 1;
            }
            tiles.push(item);
        }
        let mut result = json!({
            "match_key":match_key, "columns":sheet.columns, "rows":sheet.rows, "tiles":tiles
        });
        if let Some(link) = &link {
            add_link_quality(link, &mut result);
        }
        if pictures > 0 {
            let dir = tempfile::tempdir()?;
            let jpeg = sheet.encode(dir.path(), deadline)?;
            if jpeg.len() > MAX_IMAGE_BYTES {
                return Err(Error::new("too_large", "Request fewer frames."));
            }
            result["jpeg_base64"] = json!(STANDARD.encode(jpeg));
        }
        Ok(result)
    })
    .await
}

/// Reads the frames in order, splitting them between the decoders.
fn read(
    recording: &Recording,
    times: &[i64],
    size: (usize, usize),
    deadline: Instant,
) -> Result<Vec<(Value, Option<Vec<u8>>)>> {
    let shares = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..DECODERS)
            .map(|first| {
                scope.spawn(move || {
                    let dir = tempfile::tempdir()?;
                    times
                        .iter()
                        .skip(first)
                        .step_by(DECODERS)
                        .map(|&time| recording.frame(dir.path(), time, Some(size), deadline))
                        .collect::<Result<Vec<_>>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| {
                w.join().map_err(|_| {
                    Error::new("internal", "Operation failed. Check the server log.")
                })?
            })
            .collect::<Result<Vec<_>>>()
    })?;
    let mut shares: Vec<_> = shares.into_iter().map(Vec::into_iter).collect();
    Ok((0..times.len())
        .filter_map(|i| shares[i % DECODERS].next())
        .collect())
}

/// Time between tiles. The stop is exclusive, so adjacent ranges never repeat a time.
fn step(range: &Range<i64>, count: usize) -> Result<i64> {
    if !(2..=16).contains(&count) {
        return Err(Error::new("invalid_arguments", "Choose 2 to 16 frames."));
    }
    range
        .end
        .checked_sub(range.start)
        .map(|length| length / count as i64)
        .filter(|&step| step > 0)
        .ok_or_else(|| {
            Error::new(
                "invalid_arguments",
                "Choose a stop time after the start time.",
            )
        })
}

/// Match seconds, truncated to milliseconds. The JSON has the exact time.
fn label(us: i64) -> String {
    let ms = us.unsigned_abs() / 1000;
    let sign = if us < 0 && ms > 0 { "-" } else { "" };
    format!("{sign}{}.{:03}s", ms / 1000, ms % 1000)
}

/// RGB tiles in reading order. Each label has its own strip above the picture,
/// so it never covers the broadcast's score or timer.
struct Sheet {
    columns: usize,
    rows: usize,
    tile_width: usize,
    tile_height: usize,
    rgb: Vec<u8>,
}

impl Sheet {
    fn new(count: usize) -> Self {
        let columns = match count {
            ..=4 => 2,
            5..=9 => 3,
            _ => 4,
        };
        let rows = count.div_ceil(columns);
        let tile_width = SHEET_WIDTH / columns;
        let tile_height = tile_width * 9 / 16;
        Self {
            columns,
            rows,
            tile_width,
            tile_height,
            rgb: vec![0; SHEET_WIDTH * rows * (tile_height + LABEL_HEIGHT) * 3],
        }
    }

    fn height(&self) -> usize {
        self.rows * (self.tile_height + LABEL_HEIGHT)
    }

    fn place(&mut self, tile: usize, picture: &[u8], label: &str) {
        let left = tile % self.columns * self.tile_width;
        let top = tile / self.columns * (self.tile_height + LABEL_HEIGHT);
        for (y, line) in picture.chunks_exact(self.tile_width * 3).enumerate() {
            let at = ((top + LABEL_HEIGHT + y) * SHEET_WIDTH + left) * 3;
            self.rgb[at..at + line.len()].copy_from_slice(line);
        }
        for (i, c) in label.chars().enumerate() {
            let x = left + (2 + i * 6) * LABEL_SCALE;
            for (y, bits) in glyph(c).into_iter().enumerate() {
                for column in (0..5).filter(|column| bits >> (4 - column) & 1 == 1) {
                    self.fill(x + column * LABEL_SCALE, top + (1 + y) * LABEL_SCALE);
                }
            }
        }
    }

    /// Paints one white label pixel, scaled up.
    fn fill(&mut self, x: usize, y: usize) {
        for y in y..y + LABEL_SCALE {
            let at = (y * SHEET_WIDTH + x) * 3;
            self.rgb[at..at + LABEL_SCALE * 3].fill(255);
        }
    }

    fn encode(&self, dir: &Path, deadline: Instant) -> Result<Vec<u8>> {
        let raw = dir.join("sheet.rgb");
        let out = dir.join("sheet.jpg");
        fs::write(&raw, &self.rgb)?;
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-nostdin", "-loglevel", "error", "-y", "-f", "rawvideo"])
            .args(["-pixel_format", "rgb24", "-video_size"])
            .arg(format!("{SHEET_WIDTH}x{}", self.height()))
            .arg("-i")
            .arg(raw)
            .args(["-frames:v", "1", "-q:v", "4", "-f", "mjpeg"])
            .arg(&out)
            .stderr(Stdio::null());
        run(cmd, deadline)?;
        Ok(fs::read(out)?)
    }
}

/// A 5 by 7 bitmap, top row first with the left pixel in bit 4. Drawing these
/// here avoids FFmpeg's drawtext filter, which needs a font on the server.
fn glyph(c: char) -> [u8; 7] {
    match c {
        '0' => [0x0e, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0e],
        '1' => [0x04, 0x0c, 0x04, 0x04, 0x04, 0x04, 0x0e],
        '2' => [0x0e, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1f],
        '3' => [0x1f, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0e],
        '4' => [0x02, 0x06, 0x0a, 0x12, 0x1f, 0x02, 0x02],
        '5' => [0x1f, 0x10, 0x1e, 0x01, 0x01, 0x11, 0x0e],
        '6' => [0x06, 0x08, 0x10, 0x1e, 0x11, 0x11, 0x0e],
        '7' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0e, 0x11, 0x11, 0x0e, 0x11, 0x11, 0x0e],
        '9' => [0x0e, 0x11, 0x11, 0x0f, 0x01, 0x02, 0x0c],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0c, 0x0c],
        '-' => [0x00, 0x00, 0x00, 0x1f, 0x00, 0x00, 0x00],
        's' => [0x00, 0x00, 0x0e, 0x10, 0x0e, 0x01, 0x1e],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sheet_times_exclude_the_stop_and_reject_empty_ranges() {
        assert_eq!(step(&(0..9_000_000), 9).unwrap(), 1_000_000);
        for (start, stop, count) in [
            (5, 5, 2),
            (9, 0, 2),
            (0, 100, 1),
            (0, 100, 17),
            (i64::MIN, i64::MAX, 2),
        ] {
            let error = step(&(start..stop), count).unwrap_err();
            assert_eq!(error.code, "invalid_arguments");
        }
    }

    #[test]
    fn sheet_labels_show_signed_match_seconds() {
        assert_eq!(label(6_103_448), "6.103s");
        assert_eq!(label(-1_500_000), "-1.500s");
        assert_eq!(label(-10), "0.000s");
        assert!("0123456789.-s".chars().all(|c| glyph(c) != [0; 7]));
    }

    #[test]
    fn sheet_places_tiles_in_reading_order_without_covering_the_picture() {
        for (count, columns, rows) in [(2, 2, 1), (4, 2, 2), (5, 3, 2), (9, 3, 3), (16, 4, 4)] {
            let sheet = Sheet::new(count);
            assert_eq!((sheet.columns, sheet.rows), (columns, rows));
        }
        let mut sheet = Sheet::new(9);
        let picture = vec![7; sheet.tile_width * sheet.tile_height * 3];
        sheet.place(4, &picture, "-150.000s");
        let pixel = |x: usize, y: usize| sheet.rgb[(y * SHEET_WIDTH + x) * 3];
        let (left, top) = (640, 360 + LABEL_HEIGHT);
        assert_eq!(pixel(left, top + LABEL_HEIGHT), 7);
        assert_eq!(pixel(left + 639, top + LABEL_HEIGHT + 359), 7);
        assert_eq!(pixel(left - 1, top + LABEL_HEIGHT), 0);
        assert_eq!(pixel(left + 640, top + LABEL_HEIGHT), 0);
        let strip = top * SHEET_WIDTH * 3..(top + LABEL_HEIGHT) * SHEET_WIDTH * 3;
        assert!(sheet.rgb[strip].contains(&255));
        assert_eq!(sheet.rgb.iter().filter(|&&v| v == 7).count(), picture.len());
    }

    #[test]
    #[ignore = "requires FFmpeg on PATH"]
    fn sheet_pads_narrow_video_and_encodes_one_jpeg() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("2026new_qm33");
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
            .args(["color=white:size=64x64:rate=10", "-frames:v", "10"])
            .args(["-c:v", "mpeg4"])
            .arg(path.with_extension("mp4"));
        let deadline = Instant::now() + DECODE_LIMIT;
        run(cmd, deadline).unwrap();
        let timing = r#"[{"match_start_us":0,"match_stop_us":500000,"video_start_us":200000}]"#;
        fs::write(path.with_extension("json"), timing).unwrap();
        let recording = Recording::open(&path).unwrap();
        let mut sheet = Sheet::new(2);
        let (width, height) = (sheet.tile_width, sheet.tile_height);
        let times = [100_000, 200_000, 300_000, 900_000];
        let mut frames = read(&recording, &times, (width, height), deadline).unwrap();
        let requested: Vec<_> = frames
            .iter()
            .map(|(item, _)| &item["requested_us"])
            .collect();
        assert_eq!(json!(requested), json!(times));
        assert_eq!(frames[3].0["error"], "gap");
        let (item, picture) = frames.swap_remove(0);
        assert_eq!(item["actual_us"], 100_000);
        assert_eq!(item["video_time_us"], 300_000);
        let rgb = picture.unwrap();
        let middle = height / 2 * width * 3;
        assert!(rgb[middle] < 20);
        assert!(rgb[middle + width / 2 * 3] > 235);
        sheet.place(0, &rgb, &label(100_000));
        let jpeg = sheet.encode(dir.path(), deadline).unwrap();
        assert!(jpeg.starts_with(&[0xff, 0xd8]));
    }
}
