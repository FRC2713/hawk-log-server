use super::*;
use std::collections::BTreeMap;
pub(super) struct Sample {
    time: i64,
    value: f64,
    exact_value: String,
}
fn invalid(message: &str) -> Error {
    Error::new("invalid_candidate", message)
}
pub(super) fn numeric_samples(mut rows: duckdb::Rows<'_>, c: &Control) -> Result<Vec<Sample>> {
    let mut samples = Vec::new();
    while let Some(row) = rows.next()? {
        c.check()?;
        let value: f64 = row.get(1)?;
        if !value.is_finite() {
            return Err(invalid("Signal contains nonfinite values"));
        }
        samples.push(Sample {
            time: row.get(0)?,
            value,
            exact_value: row.get(2)?,
        });
    }
    if samples.is_empty() || samples.len() > 4096 {
        return Err(invalid(
            "Choose a field with 1 to 4096 numeric observations",
        ));
    }
    Ok(samples)
}
pub(super) fn event_offset(
    reference_time_us: i64,
    reference_offset: i64,
    target_time_us: i64,
) -> Result<i64> {
    reference_time_us
        .checked_add(reference_offset)
        .and_then(|t| t.checked_sub(target_time_us))
        .ok_or_else(|| invalid("Event offset exceeds supported range"))
}
pub(super) fn correlate(
    target_samples: &[Sample],
    reference_samples: &[Sample],
    kind: &str,
    [min_offset_us, max_offset_us, step_us]: [i64; 3],
    reference_offset: i64,
    c: &Control,
) -> Result<(f64, i64, usize)> {
    if kind == "int64"
        && target_samples.iter().chain(reference_samples).any(|s| {
            s.exact_value
                .parse::<i64>()
                .is_ok_and(|v| v.unsigned_abs() > (1u64 << 53))
        })
    {
        return Err(invalid(
            "Correlation integers must fit exact double precision",
        ));
    }
    let span = max_offset_us
        .checked_sub(min_offset_us)
        .ok_or_else(|| invalid("Invalid lag range"))?;
    if step_us <= 0 || span < 0 || span / step_us > 1000 || span % step_us != 0 {
        return Err(invalid(
            "Choose an increasing lag range with a positive step and at most 1001 offsets",
        ));
    }
    let mut refs = BTreeMap::new();
    for s in reference_samples {
        if refs
            .insert(
                s.time
                    .checked_add(reference_offset)
                    .ok_or_else(|| invalid("Reference offset exceeds supported time range"))?,
                s.value,
            )
            .is_some()
        {
            return Err(invalid("Correlation requires unique sample times"));
        }
    }
    if target_samples.windows(2).any(|s| s[0].time == s[1].time) {
        return Err(invalid("Correlation requires unique sample times"));
    }
    let mut scores = Vec::new();
    for i in 0..=span / step_us {
        c.check()?;
        let lag = min_offset_us
            .checked_add(
                i.checked_mul(step_us)
                    .ok_or_else(|| invalid("Lag overflow"))?,
            )
            .ok_or_else(|| invalid("Lag overflow"))?;
        let mut pairs = Vec::new();
        for s in target_samples {
            let time = s
                .time
                .checked_add(lag)
                .ok_or_else(|| invalid("Lag exceeds supported time range"))?;
            if let Some(v) = refs.get(&time) {
                pairs.push((s.value, *v));
            }
        }
        if pairs.len() < 4 || pairs.len() * 2 < target_samples.len().min(reference_samples.len()) {
            continue;
        }
        let n = pairs.len() as f64;
        let x = pairs.iter().map(|p| p.0).sum::<f64>() / n;
        let y = pairs.iter().map(|p| p.1).sum::<f64>() / n;
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        let (mut xx, mut yy, mut xy) = (0.0, 0.0, 0.0);
        for (a, b) in &pairs {
            xx += (a - x) * (a - x);
            yy += (b - y) * (b - y);
            xy += (a - x) * (b - y);
        }
        if !xx.is_finite() || !yy.is_finite() || !xy.is_finite() {
            continue;
        }
        let denominator = xx.sqrt() * yy.sqrt();
        if !denominator.is_finite() || denominator <= 0.0 {
            continue;
        }
        let score = xy / denominator;
        if xx > 0.0 && yy > 0.0 && score.is_finite() {
            scores.push((score.clamp(-1.0, 1.0), lag, pairs.len()));
        }
    }
    scores.sort_by(|a, b| b.0.total_cmp(&a.0));
    let best = scores
        .first()
        .ok_or_else(|| invalid("No sufficient finite varying overlap in the lag range"))?;
    if scores
        .get(1)
        .is_some_and(|next| (best.0 - next.0).abs() <= 1e-9)
    {
        return Err(invalid(
            "Correlation is ambiguous; choose events or a narrower lag range",
        ));
    }
    Ok(*best)
}
