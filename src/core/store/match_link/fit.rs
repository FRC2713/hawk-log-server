//! Fit one robot log's clock to one match video.
//!
//! The countdown on the broadcast and `MatchTime` in the log are the same value, so equal values
//! happened together. Robot speed, seen by both, checks the result independently.

/// The fewest countdown values that set a clock.
const MIN_TICKS: usize = 30;
/// A value this far from the others in its period was misread.
const MISREAD_US: i64 = 700_000;
/// Shorter spans can't separate a clock rate from a delay.
const RATE_SPAN_US: i64 = 60_000_000;
/// The match timer and the video can run up to 1% apart.
const MAX_RATE: f64 = 0.01;
const SPEED_BIN_US: i64 = 100_000;
const SPEED_SWEEP_BINS: i64 = 30;
/// Least shared driving data for a speed comparison, in bins.
const MIN_SPEED_BINS: usize = 300;

/// A countdown value and when it first appeared.
#[derive(Clone, Copy, Debug)]
pub(super) struct Tick {
    pub teleop: bool,
    pub value: i64,
    pub time_us: i64,
}

/// `match_time_us = (source_time_us - start_us) * rate`
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Line {
    pub start_us: i64,
    pub rate: f64,
}

impl Line {
    pub fn match_time(&self, source_us: i64) -> i64 {
        ((source_us - self.start_us) as f64 * self.rate).round() as i64
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct TimerFit {
    pub line: Line,
    pub ticks: usize,
    pub rejected: usize,
}

/// Keep only values seen counting down by one. This drops the first value of each period, which
/// waits for the period to start, and the first after a restart, which can appear late.
pub(super) fn ticks(readings: impl IntoIterator<Item = (bool, i64, i64)>) -> Vec<Tick> {
    let mut previous: Option<(bool, i64)> = None;
    let mut ticks = Vec::new();
    for (teleop, value, time_us) in readings {
        if previous == Some((teleop, value + 1)) && value > 0 {
            ticks.push(Tick {
                teleop,
                value,
                time_us,
            });
        }
        previous = Some((teleop, value));
    }
    ticks
}

/// A robot refreshes its countdown every `refresh` and so records each value up to that much late.
fn refresh_us(log: &[Tick]) -> Option<i64> {
    let mut gaps: Vec<_> = log
        .windows(2)
        .filter(|w| w[0].teleop == w[1].teleop && w[0].value == w[1].value + 1)
        .map(|w| w[1].time_us - w[0].time_us)
        .collect();
    gaps.sort_unstable();
    gaps.get(gaps.len() / 20).copied()
}

fn median(values: &mut [i64]) -> i64 {
    values.sort_unstable();
    values[values.len() / 2]
}

pub(super) fn fit_timer(log: &[Tick], video: &[Tick]) -> Option<TimerFit> {
    // (match time, log time - match time)
    let mut pairs = Vec::new();
    let mut shared = 0;
    for teleop in [false, true] {
        let period: Vec<_> = log
            .iter()
            .filter(|t| t.teleop == teleop)
            .filter_map(|l| {
                let v = video
                    .iter()
                    .find(|v| v.teleop == teleop && v.value == l.value)?;
                Some((v.time_us, l.time_us - v.time_us))
            })
            .collect();
        if period.is_empty() {
            continue;
        }
        shared += period.len();
        let middle = median(&mut period.iter().map(|p| p.1).collect::<Vec<_>>());
        pairs.extend(
            period
                .into_iter()
                .filter(|p| (p.1 - middle).abs() <= MISREAD_US),
        );
    }
    let rejected = shared - pairs.len();
    if pairs.len() < MIN_TICKS || rejected * 10 > shared {
        return None;
    }
    let first = pairs.iter().map(|p| p.0).min()?;
    let last = pairs.iter().map(|p| p.0).max()?;
    let middle = (first + last) / 2;
    // The delays fill a strip as wide as one refresh. Find the slope of the narrowest strip,
    // ignoring the three latest values because a few loops overrun.
    let strip = |slope: f64| {
        let mut delays: Vec<_> = pairs
            .iter()
            .map(|(t, d)| *d as f64 - slope * (t - middle) as f64)
            .collect();
        delays.sort_by(f64::total_cmp);
        (delays[0], delays[delays.len() - 4])
    };
    let mut slope = 0.0;
    if last - first >= RATE_SPAN_US {
        let slopes: Vec<_> = (-100..=100)
            .map(|i| f64::from(i) * MAX_RATE / 100.0)
            .map(|s| {
                let (low, high) = strip(s);
                (s, high - low)
            })
            .collect();
        let narrowest = slopes.iter().map(|s| s.1).fold(f64::INFINITY, f64::min);
        let good: Vec<_> = slopes
            .iter()
            .filter(|s| s.1 <= narrowest + 5_000.0)
            .map(|s| s.0)
            .collect();
        slope = (good[0] + good[good.len() - 1]) / 2.0;
    }
    let (low, high) = strip(slope);
    let width = high - low;
    let refresh = match refresh_us(log) {
        Some(gap) if gap < 800_000 => gap as f64,
        _ if width <= 100_000.0 => 0.0,
        _ => width,
    };
    if width > refresh + 100_000.0 {
        return None;
    }
    // Delays run from zero to one refresh, so the true lag is half a refresh below the middle.
    let lag = (low + high) / 2.0 - refresh / 2.0;
    // log = lag + slope * (match - middle) + match
    Some(TimerFit {
        line: Line {
            start_us: (lag - slope * middle as f64).round() as i64,
            rate: 1.0 / (1.0 + slope),
        },
        ticks: pairs.len(),
        rejected,
    })
}

#[derive(Debug, PartialEq)]
pub(super) struct SpeedFit {
    pub correlation: f64,
    /// How much later the log sees the same movement than `line` predicts.
    pub difference_us: i64,
}

fn bins(samples: impl Iterator<Item = (i64, f64)>) -> std::collections::BTreeMap<i64, f64> {
    let mut sums = std::collections::BTreeMap::new();
    for (time, value) in samples {
        let sum = sums
            .entry(time.div_euclid(SPEED_BIN_US))
            .or_insert((0.0, 0));
        *sum = (sum.0 + value, sum.1 + 1);
    }
    sums.into_iter()
        .map(|(bin, (sum, n))| (bin, sum / f64::from(n)))
        .collect()
}

fn correlation(pairs: &[(f64, f64)]) -> f64 {
    let n = pairs.len() as f64;
    let mean = |f: fn(&(f64, f64)) -> f64| pairs.iter().map(f).sum::<f64>() / n;
    let (a, b) = (mean(|p| p.0), mean(|p| p.1));
    let sum = |f: &dyn Fn(f64, f64) -> f64| pairs.iter().map(|p| f(p.0 - a, p.1 - b)).sum::<f64>();
    let spread = (sum(&|x, _| x * x) * sum(&|_, y| y * y)).sqrt();
    if spread > 0.0 {
        sum(&|x, y| x * y) / spread
    } else {
        0.0
    }
}

/// Slide the log's speed past the video's and keep the best match.
pub(super) fn fit_speed(log: &[(i64, f64)], video: &[(i64, f64)], line: Line) -> Option<SpeedFit> {
    let robot = bins(log.iter().map(|&(t, v)| (line.match_time(t), v)));
    let video = bins(video.iter().copied());
    let mut best: Option<SpeedFit> = None;
    for shift in -SPEED_SWEEP_BINS..=SPEED_SWEEP_BINS {
        let pairs: Vec<_> = video
            .iter()
            .filter_map(|(bin, v)| Some((*v, *robot.get(&(bin + shift))?)))
            .collect();
        if pairs.len() < MIN_SPEED_BINS {
            continue;
        }
        let fit = SpeedFit {
            correlation: correlation(&pairs),
            difference_us: shift * SPEED_BIN_US,
        };
        if best
            .as_ref()
            .is_none_or(|b| fit.correlation > b.correlation)
        {
            best = Some(fit);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: f64 = 1e6;

    /// Countdown values 20 to 1 in auto and 140 to 1 in teleop, `second` apart.
    fn countdown(second: f64) -> Vec<(bool, i64, i64)> {
        let auto = (1..=20).rev().map(|v| (false, v, 20 - v));
        let teleop = (1..=140).rev().map(|v| (true, v, 24 + 140 - v));
        auto.chain(teleop)
            .map(|(period, v, t)| (period, v, (t as f64 * second * S) as i64))
            .collect()
    }

    /// A robot log that is `lag` seconds late at the start, runs at `rate` and refreshes its
    /// countdown every 0.6 s.
    fn robot(video: &[(bool, i64, i64)], lag: f64, rate: f64) -> Vec<(bool, i64, i64)> {
        video
            .iter()
            .map(|&(teleop, v, t)| {
                let time = lag * S + t as f64 * rate;
                let refreshed = (time / (0.6 * S)).ceil() * 0.6 * S;
                (teleop, v, refreshed as i64)
            })
            .collect()
    }

    fn lag_at(line: Line, seconds: f64) -> f64 {
        line.start_us as f64 / S + seconds / line.rate - seconds
    }

    #[test]
    fn timer_finds_the_lag_and_rate() {
        for (lag, rate, second) in [
            (0.5, 1.0, 1.0),
            (0.5, 1.002, 1.0),
            (-0.3, 0.998, 1.0),
            // A slow match timer affects both clocks alike.
            (0.5, 1.0, 1.01),
        ] {
            let video = countdown(second);
            let log = ticks(robot(&video, lag, rate));
            let fit = fit_timer(&log, &ticks(video)).unwrap();
            for at in [10.0, 160.0] {
                let expected = lag + at * (rate - 1.0);
                let error = lag_at(fit.line, at) - expected;
                assert!(error.abs() < 0.1, "{lag} {rate} {second} at {at}: {error}");
            }
            assert_eq!((fit.ticks, fit.rejected), (158, 0));
        }
    }

    #[test]
    fn timer_uses_what_a_restarted_log_has_left() {
        let video = countdown(1.0);
        let mut log = robot(&video, 0.5, 1.0);
        log.retain(|&(teleop, v, _)| teleop && v <= 67);
        let fit = fit_timer(&ticks(log), &ticks(video)).unwrap();
        assert_eq!(fit.ticks, 66);
        assert!((lag_at(fit.line, 130.0) - 0.5).abs() < 0.15);
    }

    #[test]
    fn timer_rejects_misread_values_and_short_fits() {
        let video = ticks(countdown(1.0));
        let log = ticks(robot(&countdown(1.0), 0.5, 1.0));
        let mut misread = video.clone();
        for i in [30, 50, 70, 90, 110] {
            misread[i].time_us += 3_000_000;
        }
        let fit = fit_timer(&log, &misread).unwrap();
        assert_eq!((fit.ticks, fit.rejected), (153, 5));
        assert!((lag_at(fit.line, 60.0) - 0.5).abs() < 0.1);
        for tick in &mut misread[20..60] {
            tick.time_us += 3_000_000;
        }
        assert_eq!(fit_timer(&log, &misread), None, "too many misread");
        assert!(fit_timer(&log[60..90], &video).is_some());
        assert_eq!(fit_timer(&log[60..89], &video), None);
        assert_eq!(fit_timer(&log, &[]), None);
    }

    #[test]
    fn speed_finds_the_remaining_difference() {
        let speed = |t: f64| 2.0 + (t * t / 9.0).sin();
        let video: Vec<_> = (0..600)
            .map(|i| f64::from(i) / 10.0)
            .map(|t| ((t * S) as i64, speed(t)))
            .collect();
        let log: Vec<_> = (0..3000)
            .map(|i| f64::from(i) / 50.0)
            .map(|t| ((t * S) as i64 + 5_700_000, speed(t)))
            .collect();
        let line = Line {
            start_us: 5_000_000,
            rate: 1.0,
        };
        let fit = fit_speed(&log, &video, line).unwrap();
        assert_eq!(fit.difference_us, 700_000);
        assert!(fit.correlation > 0.95);
        assert_eq!(
            fit_speed(&log[..1000], &video, line),
            None,
            "20 s is too short"
        );
    }
}
