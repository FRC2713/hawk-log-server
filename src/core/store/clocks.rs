//! Constant-offset placement of each source from measured clock evidence.
//!
//! Each source file has one continuous clock. Neither WPILog nor Hoot restarts its clock inside a
//! file, and Hoot logs store frames late, so file order is never evidence of a clock change.
//!
//! Real evidence is never exact. A WPILog reads the wall clock partway through its loop, so every
//! anchor is late by a positive delay; the smallest is the best estimate. Enable transitions are
//! logged once per 20 ms loop in a WPILog and once per device in a Hoot log, so they match within
//! a tolerance and the largest miss is reported.
use super::*;
use std::collections::BTreeMap;

/// Edges closer than this are one event, and two events must agree within it to match.
const TOLERANCE_US: i64 = 100_000;
/// Anchors are grouped into windows of this length to follow the clock's drift.
const ANCHOR_WINDOW_US: i64 = 10_000_000;
/// After startup, window minima that spread wider than this mean the wall clock was stepped.
const ANCHOR_DRIFT_LIMIT_US: i64 = 100_000;

#[derive(Default, Debug)]
pub(super) struct Clock {
    pub(super) source: String,
    start: i64,
    end: i64,
    anchors: Vec<(i64, i64, i64)>, // sequence, source time, epoch minus source
    /// Epoch minus source time and its drift, when the anchors agree.
    epoch: Option<(i64, i64)>,
    pub(super) conflict: bool,
    edges: Vec<(i64, bool)>,
    bus_edges: Vec<(i64, bool)>,
    device_edges: Vec<(i64, bool)>,
    has_bus: bool,
    state: BTreeMap<String, bool>,
    valid: bool,
    contradictory: bool,
}

impl Clock {
    pub(super) fn has_evidence(&self) -> bool {
        self.epoch.is_some() || self.edges.len() >= 3
    }

    /// Coarse Hoot start times can identify a capture, but are not precise
    /// enough to place individual samples on another logger's clock.
    pub(super) fn same_capture(
        &self,
        other: &Self,
        header: Option<i64>,
        other_header: Option<i64>,
        c: &Control,
    ) -> Result<bool> {
        if self.conflict || other.conflict {
            return Ok(false);
        }
        let wall = self
            .epoch
            .map(|e| e.0)
            .or(header)
            .zip(other.epoch.map(|e| e.0).or(other_header));
        if let Some((a, b)) = wall {
            let delta = i128::from(b) - i128::from(a);
            if i128::from(self.start) > i128::from(other.end) + delta
                || i128::from(self.end) < i128::from(other.start) + delta
            {
                return Ok(false);
            }
        }
        if self.edges.len() >= 3 && other.edges.len() >= 3 {
            let Some((offset, _)) = transition_offset(self, other, c)? else {
                return Ok(false);
            };
            // A Hoot header can predate the record clock by several seconds.
            // Only precise anchors can contradict a measured transition offset.
            return Ok(self.epoch.zip(other.epoch).is_none_or(|((a, _), (b, _))| {
                b.checked_sub(a)
                    .is_some_and(|delta| delta.abs_diff(offset) <= TOLERANCE_US as u64)
            }));
        }
        Ok(wall.is_some())
    }

    pub(super) fn new(source: String, start: i64, end: i64) -> Self {
        Self {
            source,
            start,
            end,
            ..Default::default()
        }
    }
}

/// The smallest anchor and how far later windows' minima drift above it. A leading run of windows
/// above the median is startup, when loops overrun; a step later in the log is a conflict.
fn anchor_estimate(anchors: &[(i64, i64, i64)]) -> Option<(i64, i64)> {
    if anchors.len() < 2 {
        return None;
    }
    let mut values: Vec<i64> = anchors.iter().map(|a| a.2).collect();
    values.sort_unstable();
    let (low, median) = (values[0], values[(values.len() - 1) / 2]);
    let mut windows = BTreeMap::new();
    for &(_, time, value) in anchors {
        windows
            .entry(time.div_euclid(ANCHOR_WINDOW_US))
            .and_modify(|m: &mut i64| *m = (*m).min(value))
            .or_insert(value);
    }
    let drift = windows
        .values()
        .skip_while(|m| **m > median)
        .map(|m| m.saturating_sub(low))
        .max()?;
    Some((low, drift))
}

/// Same-direction edges within the tolerance are one event at the earliest time, and an event
/// reversed within the tolerance is a glitch that removes both.
fn events(mut raw: Vec<(i64, bool)>) -> Vec<(i64, bool)> {
    raw.sort_unstable();
    let mut merged: Vec<(i64, bool, i64)> = Vec::new();
    for (time, state) in raw {
        if let Some(last) = merged.last_mut()
            && last.1 == state
            && time.saturating_sub(last.2) <= TOLERANCE_US
        {
            last.2 = time;
            continue;
        }
        merged.push((time, state, time));
    }
    let mut clean: Vec<(i64, bool, i64)> = Vec::new();
    for event in merged {
        if clean
            .last()
            .is_some_and(|last| last.1 != event.1 && event.0.saturating_sub(last.2) <= TOLERANCE_US)
        {
            clean.pop();
            continue;
        }
        clean.push(event);
    }
    clean
        .into_iter()
        .map(|(time, state, _)| (time, state))
        .collect()
}

/// The unique offset at which every event well inside the overlap pairs in order with one of the same
/// direction within the tolerance, with at least three pairs. Returns the median difference and
/// the largest miss.
fn transition_offset(reference: &Clock, target: &Clock, c: &Control) -> Result<Option<(i64, i64)>> {
    let mut tried: Vec<i64> = Vec::new();
    let mut found: Vec<(i64, i64)> = Vec::new();
    for &(a, direction) in &reference.edges {
        for &(b, other) in &target.edges {
            c.check()?;
            if direction != other {
                continue;
            }
            let Some(offset) = a.checked_sub(b) else {
                continue;
            };
            if tried
                .iter()
                .any(|t| t.abs_diff(offset) <= 2 * TOLERANCE_US as u64)
            {
                continue;
            }
            tried.push(offset);
            let (Some(start), Some(end)) = (
                target.start.checked_add(offset),
                target.end.checked_add(offset),
            ) else {
                continue;
            };
            // Edges within the tolerance of either end could fall inside for one source only.
            let lo = reference.start.max(start).saturating_add(TOLERANCE_US);
            let hi = reference.end.min(end).saturating_sub(TOLERANCE_US);
            let inside = |t: &i64| lo < *t && *t < hi;
            let left: Vec<_> = reference.edges.iter().filter(|(t, _)| inside(t)).collect();
            let right: Vec<_> = target
                .edges
                .iter()
                .filter(|(t, _)| t.checked_add(offset).is_some_and(|t| inside(&t)))
                .collect();
            if left.len() < 3 || left.len() != right.len() {
                continue;
            }
            let mut differences = Vec::with_capacity(left.len());
            for (l, r) in left.iter().zip(&right) {
                let Some(difference) = l.0.checked_sub(r.0) else {
                    break;
                };
                if l.1 != r.1 || difference.abs_diff(offset) > TOLERANCE_US as u64 {
                    break;
                }
                differences.push(difference);
            }
            if differences.len() != left.len() {
                continue;
            }
            differences.sort_unstable();
            let middle = differences.len() / 2;
            let median = if differences.len() % 2 == 0 {
                ((differences[middle - 1] as i128 + differences[middle] as i128) / 2) as i64
            } else {
                differences[middle]
            };
            let miss = differences
                .iter()
                .map(|d| (d - median).abs())
                .max()
                .unwrap_or(0);
            if miss <= TOLERANCE_US
                && !found
                    .iter()
                    .any(|(f, _)| f.abs_diff(median) <= 2 * TOLERANCE_US as u64)
            {
                found.push((median, miss));
            }
        }
    }
    Ok((found.len() == 1).then(|| found[0]))
}

#[derive(Clone, Copy)]
enum Evidence {
    TimeValid,
    EpochTime,
    /// One enable signal per source: the WPILog's, or the Hoot logger's own bus-level boolean.
    Enabled,
    /// Per-device enable strings, used only when a Hoot log has no bus-level signal.
    DeviceEnabled,
}
pub(super) fn load_evidence(conn: &Connection, output: &mut [Clock], c: &Control) -> Result<()> {
    let ids = output
        .iter()
        .map(|clock| literal(&clock.source))
        .collect::<Vec<_>>()
        .join(",");
    let mut fields = conn.prepare(&format!(
        "SELECT f.field_id, f.name, f.declared_type, f.metadata, s.format
         FROM fields f JOIN source_files s USING(source_id)
         WHERE f.source_id IN ({ids})"
    ))?;
    let mut rows = fields.query([])?;
    let mut evidence = BTreeMap::new();
    while let Some(row) = rows.next()? {
        c.check()?;
        let (id, name, kind, format): (String, String, String, String) =
            (row.get(0)?, row.get(1)?, row.get(2)?, row.get(4)?);
        let role = if format == "wpilog" {
            match (name.as_str(), kind.as_str()) {
                ("/SystemStats/SystemTimeValid", "boolean") => Some(Evidence::TimeValid),
                ("/SystemStats/EpochTimeMicros", "int64") => Some(Evidence::EpochTime),
                ("/DriverStation/Enabled", "boolean") => Some(Evidence::Enabled),
                _ => None,
            }
        } else if kind == "string" || kind == "boolean" {
            let metadata: String = row.get(3)?;
            let metadata: serde_json::Value = serde_json::from_str(&metadata).unwrap_or_default();
            if kind == "boolean" {
                (name == "RobotEnable" && metadata["source"] == "custom")
                    .then_some(Evidence::Enabled)
            } else {
                (metadata["source"] == "phoenix_can"
                    && metadata["support"] == "full"
                    && metadata["raw_id"]
                        .as_u64()
                        .is_some_and(|id| id >> 16 == 1807))
                .then_some(Evidence::DeviceEnabled)
            }
        } else {
            None
        };
        if let Some(role) = role {
            evidence.insert(id, role);
        }
    }
    if evidence.is_empty() {
        return Ok(());
    }
    let field_ids = evidence
        .keys()
        .map(|id| literal(id))
        .collect::<Vec<_>>()
        .join(",");
    // Equal times keep file order, so a validity flag logged with its anchor still precedes it.
    let mut statement = conn.prepare(&format!("SELECT t.source_id,t.source_sequence,t.source_time_us,t.field_id,t.value_boolean,t.value_bigint,t.value_varchar FROM telemetry.clock_inputs t WHERE t.field_id IN ({field_ids}) ORDER BY t.source_id,t.source_time_us,t.source_sequence"))?;
    let mut rows = statement.query([])?;
    let mut index = 0;
    while let Some(row) = rows.next()? {
        c.check()?;
        let source: String = row.get(0)?;
        while output.get(index).is_some_and(|clock| clock.source < source) {
            index += 1;
        }
        let Some(clock) = output.get_mut(index).filter(|clock| clock.source == source) else {
            continue;
        };
        let sequence: i64 = row.get(1)?;
        let time: i64 = row.get(2)?;
        let field: String = row.get(3)?;
        let role = evidence[&field];
        let state = match role {
            Evidence::TimeValid => {
                clock.valid = row.get::<_, Option<bool>>(4)? == Some(true);
                None
            }
            Evidence::EpochTime => {
                if clock.valid {
                    let integer: Option<i64> = row.get(5)?;
                    if let Some(epoch) =
                        integer.filter(|v| *v > 0).and_then(|v| v.checked_sub(time))
                    {
                        clock.anchors.push((sequence, time, epoch));
                    } else {
                        clock.contradictory = true;
                    }
                }
                None
            }
            Evidence::Enabled => {
                clock.has_bus = true;
                row.get::<_, Option<bool>>(4)?
            }
            Evidence::DeviceEnabled => match row.get::<_, Option<String>>(6)?.as_deref() {
                Some("Enabled") => Some(true),
                Some("Disabled") => Some(false),
                _ => None,
            },
        };
        if let Some(state) = state
            && clock
                .state
                .insert(field, state)
                .is_some_and(|old| old != state)
        {
            if matches!(role, Evidence::DeviceEnabled) {
                clock.device_edges.push((time, state));
            } else {
                clock.bus_edges.push((time, state));
            }
        }
    }
    for clock in output {
        // Each device reports the same edge a few milliseconds apart; the bus signal reports it once.
        let raw = if clock.has_bus {
            std::mem::take(&mut clock.bus_edges)
        } else {
            std::mem::take(&mut clock.device_edges)
        };
        clock.edges = events(raw);
        let estimate = anchor_estimate(&clock.anchors);
        clock.conflict =
            clock.contradictory || estimate.is_some_and(|(_, drift)| drift > ANCHOR_DRIFT_LIMIT_US);
        clock.epoch = estimate.filter(|_| !clock.conflict);
    }
    Ok(())
}

pub(super) struct Estimate {
    pub(super) offset: Option<i64>,
    pub(super) method: Option<&'static str>,
    /// Largest measured disagreement. This cannot bound a shared systematic delay.
    pub(super) residual: Option<i64>,
    pub(super) warning: &'static str,
}

/// Match a pair of clocks and express the result in the reference's session time.
pub(super) fn estimate(
    clock: &Clock,
    reference: Option<&Clock>,
    reference_offset: i64,
    c: &Control,
) -> Result<Estimate> {
    let unknown = |warning| Estimate {
        offset: None,
        method: None,
        residual: None,
        warning,
    };
    let Some(reference) = reference else {
        return Ok(unknown("No matching clock evidence"));
    };
    let (delta, method, residual) = if clock.source == reference.source {
        (Some(0), "source_reference", None)
    } else if let (Some((a, a_drift)), Some((b, b_drift))) = (reference.epoch, clock.epoch) {
        (b.checked_sub(a), "clock_anchor", Some(a_drift + b_drift))
    } else if let Some((value, miss)) = transition_offset(reference, clock, c)? {
        (Some(value), "state_transitions", Some(miss))
    } else if clock.conflict || reference.conflict {
        return Ok(unknown("Conflicting clock anchors"));
    } else {
        return Ok(unknown("No matching clock evidence"));
    };
    let offset = delta
        .and_then(|d| reference_offset.checked_add(d))
        .filter(|&o| clock.start.checked_add(o).is_some() && clock.end.checked_add(o).is_some());
    if offset.is_none() {
        return Ok(unknown("Clock offset exceeds supported range"));
    }
    Ok(Estimate {
        offset,
        method: Some(method),
        residual,
        warning: "",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const S: i64 = 1_000_000;
    const MS: i64 = 1_000;
    fn clock(start: i64, end: i64, edges: &[(i64, bool)]) -> Clock {
        Clock {
            start,
            end,
            edges: edges.to_vec(),
            ..Default::default()
        }
    }
    #[test]
    fn pairing_uses_header_for_overlap_and_edges_for_precision() {
        let c = Control::default();
        let edges = [(5 * S, true), (20 * S, false), (24 * S, true)];
        let mut wp = clock(0, 150 * S, &edges);
        let mut other = clock(0, 150 * S, &edges);
        let epoch = 1_773_505_450 * S;
        wp.epoch = Some((epoch, 0));
        assert!(
            wp.same_capture(&other, None, Some(epoch + 2 * S), &c)
                .unwrap()
        );
        assert!(
            !wp.same_capture(&other, None, Some(epoch + 300 * S), &c)
                .unwrap()
        );
        other.epoch = Some((epoch + 2 * S, 0));
        assert!(!wp.same_capture(&other, None, None, &c).unwrap());
        other.epoch = Some((epoch, 0));
        assert!(wp.same_capture(&other, None, None, &c).unwrap());
        other.conflict = true;
        assert!(!wp.same_capture(&other, None, None, &c).unwrap());
    }
    #[test]
    fn anchors_take_the_smallest_delay_and_ignore_only_startup() {
        let base = 1_773_533_509_631_356;
        // Startup loops overrun in the first window; afterwards the smallest delay drifts 3 ms.
        let settled = [
            (1, 1_200 * MS),
            (12, 5 * MS),
            (13, 0),
            (25, 3 * MS),
            (26, 8 * MS),
        ];
        let anchors: Vec<_> = settled
            .iter()
            .map(|&(t, delay)| (0, t * S, base + delay))
            .collect();
        assert_eq!(anchor_estimate(&anchors), Some((base, 3 * MS)));
        // A step after startup is drift beyond the limit.
        let stepped: Vec<_> = [(1, 0), (12, 0), (25, 500 * MS), (36, 500 * MS)]
            .iter()
            .map(|&(t, delay)| (0, t * S, base + delay))
            .collect();
        assert!(anchor_estimate(&stepped).unwrap().1 > ANCHOR_DRIFT_LIMIT_US);
        assert_eq!(anchor_estimate(&anchors[..1]), None);
    }
    #[test]
    fn device_edges_merge_and_glitches_cancel() {
        let raw = vec![
            (20 * MS, true),
            (0, true),
            (5 * MS, true),
            (5 * S, false),
            (5 * S + 20 * MS, true),
            (9 * S, false),
        ];
        assert_eq!(events(raw), vec![(0, true), (9 * S, false)]);
    }
    #[test]
    fn transitions_match_within_tolerance_and_reject_ambiguity() {
        let c = Control::default();
        // A real match: auto, a four-second gap, teleop. The WPILog's loop adds up to 30 ms.
        let hoot = [
            (86 * S, true),
            (106_700 * MS, false),
            (110_650 * MS, true),
            (251 * S, false),
        ];
        let offset = 15_870 * MS;
        let jitter = [10 * MS, -20 * MS, 30 * MS, 0];
        let wpilog: Vec<_> = hoot
            .iter()
            .zip(jitter)
            .map(|(&(t, d), j)| (t + offset + j, d))
            .collect();
        let reference = clock(0, 320 * S, &wpilog);
        let target = clock(0, 307 * S, &hoot);
        let (found, miss) = transition_offset(&reference, &target, &c).unwrap().unwrap();
        assert_eq!(found, offset + 5 * MS);
        assert_eq!(miss, 25 * MS);
        // An event without a partner inside the overlap rejects the offset.
        let mut extra = hoot.to_vec();
        extra.push((200 * S, false));
        extra.push((201 * S, true));
        extra.sort();
        assert_eq!(
            transition_offset(&reference, &clock(0, 307 * S, &extra), &c).unwrap(),
            None
        );
        // A periodic pattern matches at several offsets, so none is chosen.
        let periodic: Vec<_> = (0..9).map(|i| (i * S, i % 2 == 0)).collect();
        let shifted: Vec<_> = periodic.iter().map(|&(t, d)| (t + 100 * S, d)).collect();
        assert_eq!(
            transition_offset(
                &clock(0, 8 * S, &periodic),
                &clock(100 * S, 108 * S, &shifted),
                &c
            )
            .unwrap(),
            None
        );
        // A miss beyond the tolerance is not a match.
        let mut far = wpilog.clone();
        far[2].0 += 200 * MS;
        assert_eq!(
            transition_offset(&clock(0, 320 * S, &far), &target, &c).unwrap(),
            None
        );
    }
}
