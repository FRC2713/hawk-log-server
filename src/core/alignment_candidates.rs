//! Explicit, immutable alignment reviews. Reports are portable data, not executable code.
use super::*;
use duckdb::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const MAX_ARTIFACT_BYTES: usize = 1024 * 1024;
const WARNING: &str = "Timing uncertainty unknown; source-local carry only";
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateRequest {
    pub session: String,
    pub source: String,
    pub field: String,
    pub reference_source: String,
    pub reference_field: String,
    pub proposal: Proposal,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum Proposal {
    ManualOffset {
        offset_us: i64,
    },
    ManualEvent {
        reference_time_us: i64,
        target_time_us: i64,
    },
    Correlation {
        min_offset_us: i64,
        max_offset_us: i64,
        step_us: i64,
    },
}
#[derive(Debug, Serialize)]
pub struct CandidateReport {
    pub html: String,
    pub digest: String,
    pub offset_us: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Placement {
    pub session: String,
    pub source: String,
    pub start: i64,
    pub end: i64,
    pub offset: Option<i64>,
    pub method: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Sample {
    sequence: i64,
    time: i64,
    value: f64,
    exact_value: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Candidate {
    version: u32,
    library: String,
    revision: i64,
    fingerprint: String,
    request: CandidateRequest,
    pub target: Placement,
    pub reference: Placement,
    pub offset_us: i64,
    pub method: String,
    similarity: Option<f64>,
    overlap: usize,
    target_label: String,
    reference_label: String,
    target_samples: Vec<Sample>,
    reference_samples: Vec<Sample>,
}
fn invalid(message: &str) -> Error {
    Error::new("invalid_candidate", message)
}
fn encode<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| invalid(&e.to_string()))
}
fn hash(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}
fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
pub(crate) fn placement(conn: &Connection, source: &str) -> Result<Placement> {
    let mut statement=conn.prepare("SELECT session_id,source_id,start_time_us,end_time_us,offset_us,method FROM catalog.alignments WHERE source_id=?")?;
    let mut rows = statement.query([source])?;
    let row = rows
        .next()?
        .ok_or_else(|| invalid("Source has no clock placement"))?;
    Ok(Placement {
        session: row.get(0)?,
        source: row.get(1)?,
        start: row.get(2)?,
        end: row.get(3)?,
        offset: row.get(4)?,
        method: row.get(5)?,
    })
}
fn fingerprint(conn: &Connection, c: &Control) -> Result<String> {
    let mut digest = Sha256::new();
    for table in [
        "library",
        "sources",
        "recordings",
        "sessions",
        "fields",
        "signals",
        "signal_fields",
        "signal_aliases",
        "session_references",
        "alignments",
    ] {
        c.check()?;
        digest.update(table);
        let mut statement = conn.prepare(&format!("SELECT * FROM catalog.{table} ORDER BY ALL"))?;
        let mut rows = statement.query([])?;
        let columns = rows.as_ref().unwrap().column_count();
        while let Some(row) = rows.next()? {
            c.check()?;
            let values = (0..columns)
                .map(|i| {
                    row.get::<_, duckdb::types::Value>(i)
                        .map_err(Error::from)
                        .and_then(super::query::encode)
                })
                .collect::<Result<Vec<_>>>()?;
            let value = encode(&values)?;
            digest.update((value.len() as u64).to_le_bytes());
            digest.update(value.as_bytes());
        }
    }
    Ok(format!("{:x}", digest.finalize()))
}
fn samples(
    conn: &Connection,
    p: &Placement,
    field: &str,
    c: &Control,
) -> Result<(String, String, String, Vec<Sample>)> {
    let metadata=conn.prepare("SELECT f.robot_id,f.name,f.declared_type,f.metadata FROM catalog.fields f WHERE f.id=? AND f.source_id=?")?.query_map(params![field,p.source],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;
    let (robot, name, kind, metadata) = metadata
        .first()
        .ok_or_else(|| invalid("Choose a field belonging to the selected source"))?;
    if !matches!(kind.as_str(), "double" | "float" | "int64") {
        return Err(invalid("Choose numeric fields"));
    }
    let column = match kind.as_str() {
        "int64" => "value_bigint",
        "float" => "value_float",
        _ => "value_double",
    };
    let sql = format!(
        "SELECT source_sequence,source_time_us,CAST({column} AS DOUBLE),CAST({column} AS VARCHAR) FROM telemetry.robot_{robot} WHERE source_id=? AND field_id=? ORDER BY source_time_us,source_sequence LIMIT 4097"
    );
    let mut statement = conn.prepare(&sql)?;
    let samples = numeric_samples(statement.query(params![p.source, field])?, c)?;
    Ok((
        format!("{name} ({kind}); metadata: {metadata}"),
        kind.clone(),
        metadata.clone(),
        samples,
    ))
}

pub(super) fn numeric_samples(mut rows: duckdb::Rows<'_>, c: &Control) -> Result<Vec<Sample>> {
    let mut samples = Vec::new();
    while let Some(row) = rows.next()? {
        c.check()?;
        let value: f64 = row.get(2)?;
        if !value.is_finite() {
            return Err(invalid("Signal contains nonfinite values"));
        }
        samples.push(Sample {
            sequence: row.get(0)?,
            time: row.get(1)?,
            value,
            exact_value: row.get(3)?,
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
fn build(conn: &Connection, request: &CandidateRequest, c: &Control) -> Result<Candidate> {
    c.check()?;
    let target = placement(conn, &request.source)?;
    let reference = placement(conn, &request.reference_source)?;
    if target.session != request.session
        || reference.session != request.session
        || target.method.as_deref() == Some("source_reference")
        || reference.method.as_deref() != Some("source_reference")
    {
        return Err(invalid(
            "Choose a target and the established reference source in the same session",
        ));
    }
    let (target_label, kind, _, target_samples) = samples(conn, &target, &request.field, c)?;
    let (reference_label, other_kind, _, reference_samples) =
        samples(conn, &reference, &request.reference_field, c)?;
    let mut similarity = None;
    let mut overlap = 0;
    let (offset_us, method) = match request.proposal {
        Proposal::ManualOffset { offset_us } => (offset_us, "manual_offset"),
        Proposal::ManualEvent {
            reference_time_us,
            target_time_us,
        } => {
            if !reference_samples
                .iter()
                .any(|s| s.time == reference_time_us)
                || !target_samples.iter().any(|s| s.time == target_time_us)
            {
                return Err(invalid(
                    "Select observed event times in both selected fields",
                ));
            }
            (
                event_offset(reference_time_us, reference.offset.unwrap(), target_time_us)?,
                "manual_event",
            )
        }
        Proposal::Correlation {
            min_offset_us,
            max_offset_us,
            step_us,
        } => {
            let linked: bool = conn.query_row(
                "SELECT a.column_name=b.column_name OR EXISTS (
                SELECT 1 FROM catalog.signal_fields x JOIN catalog.signal_fields y USING(signal_id)
                WHERE 'f_' || x.field_id=a.column_name AND 'f_' || y.field_id=b.column_name
            ) FROM catalog.fields a,catalog.fields b WHERE a.id=? AND b.id=?",
                params![request.field, request.reference_field],
                |r| r.get(0),
            )?;
            if kind != other_kind || !linked {
                return Err(invalid(
                    "Choose the same numeric signal or explicitly mapped numeric fields",
                ));
            }
            let (score, offset, count) = correlate(
                &target_samples,
                &reference_samples,
                &kind,
                [min_offset_us, max_offset_us, step_us],
                reference.offset.unwrap(),
                c,
            )?;
            similarity = Some(score);
            overlap = count;
            (offset, "correlation")
        }
    };
    if target.start.checked_add(offset_us).is_none() || target.end.checked_add(offset_us).is_none()
    {
        return Err(invalid("Offset exceeds supported time range"));
    }
    let (library, revision) = conn.query_row(
        "SELECT id,modified_sequence FROM catalog.library",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(Candidate {
        version: 1,
        library,
        revision,
        fingerprint: fingerprint(conn, c)?,
        request: request.clone(),
        target,
        reference,
        offset_us,
        method: method.into(),
        similarity,
        overlap,
        target_label,
        reference_label,
        target_samples,
        reference_samples,
    })
}
fn render(candidate: &Candidate) -> Result<CandidateReport> {
    let payload = encode(candidate)?;
    let digest = hash(&payload);
    let method = match candidate.method.as_str() {
        "manual_offset" => "Manual offset",
        "manual_event" => "Manual event",
        "correlation" => "Signal correlation",
        other => other,
    };
    let similarity = candidate.similarity.map_or_else(String::new, |score| {
        format!(" Similarity: {score:.6}; {} matching observations. Similarity does not measure timing uncertainty.", candidate.overlap)
    });
    let mut html = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'\"><title>Alignment candidate</title><style>body{{font:16px sans-serif;max-width:1100px;margin:2em auto}}td,th{{padding:.4em;border:1px solid #bbb}}svg{{border:1px solid #aaa;width:100%;height:220px}}polyline{{fill:none;stroke-width:2}}</style><h1>Alignment candidate</h1><p>Digest: {digest}</p><p>{}; proposed offset: {} us. Timing uncertainty unknown. Values carry forward only within each source.{similarity}</p><details><summary>Sources and field details</summary><p>Target: {} — {}<br>Reference: {} — {}</p></details>",
        escape(method),
        candidate.offset_us,
        escape(&candidate.target.source),
        escape(&candidate.target_label),
        escape(&candidate.reference.source),
        escape(&candidate.reference_label)
    );
    for (title, offset) in [
        ("Before", candidate.target.offset),
        ("After", Some(candidate.offset_us)),
    ] {
        html.push_str(&format!("<h2>{title}</h2><p>Blue: reference. Orange: target. Horizontal axis: session time (us); vertical axis: selected field value.</p>"));
        if offset.is_none() {
            html.push_str("<p>Target has no current session placement. Before overlay uses raw source times, which are not synchronized.</p>");
        }
        {
            let offset = offset.unwrap_or(0);
            let points: Vec<_> = candidate
                .reference_samples
                .iter()
                .map(|s| (s.time as f64, s.value, 0))
                .chain(
                    candidate
                        .target_samples
                        .iter()
                        .map(|s| ((s.time as i128 + offset as i128) as f64, s.value, 1)),
                )
                .collect();
            let minx = points.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
            let maxx = points.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
            let miny = points.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
            let maxy = points.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
            html.push_str(
                "<svg viewBox=\"0 0 1000 220\" role=\"img\" aria-label=\"Signal overlay\">",
            );
            for (id, color) in [(0, "#1264a3"), (1, "#cc5500")] {
                let coords = points
                    .iter()
                    .filter(|p| p.2 == id)
                    .map(|p| {
                        format!(
                            "{:.2},{:.2}",
                            20.0 + 960.0 * (p.0 - minx) / (maxx - minx).max(1.0),
                            200.0 - 180.0 * (p.1 - miny) / (maxy - miny).max(1.0)
                        )
                    })
                    .collect::<Vec<_>>();
                // A one-point polyline has no visible stroke. Different marker sizes
                // keep both series visible when the proposed placement coincides.
                if let [point] = coords.as_slice() {
                    let (x, y) = point.split_once(',').expect("formatted coordinate pair");
                    let radius = if id == 0 { 6 } else { 3 };
                    html.push_str(&format!(
                        "<circle cx=\"{x}\" cy=\"{y}\" r=\"{radius}\" fill=\"{color}\"/>"
                    ));
                }
                let coords = coords.join(" ");
                html.push_str(&format!(
                    "<polyline stroke=\"{color}\" points=\"{coords}\"/>"
                ));
            }
            html.push_str(&format!("<text x=\"20\" y=\"216\" font-size=\"12\">{minx} us</text><text x=\"880\" y=\"216\" font-size=\"12\">{maxx} us</text><text x=\"20\" y=\"14\" font-size=\"12\">Value range: {miny} to {maxy}</text></svg>"));
        }
    }
    html.push_str("<h2>Exact observations</h2><table><tr><th>Source</th><th>Sequence</th><th>Raw time (us)</th><th>Current time (us)</th><th>Proposed time (us)</th><th>Value</th></tr>");
    for (name, samples, before, after) in [
        (
            "Reference",
            &candidate.reference_samples,
            candidate.reference.offset,
            candidate.reference.offset.unwrap_or(0),
        ),
        (
            "Target",
            &candidate.target_samples,
            candidate.target.offset,
            candidate.offset_us,
        ),
    ] {
        for s in samples {
            let current = before
                .map(|o| (s.time as i128 + o as i128).to_string())
                .unwrap_or_else(|| "Unknown".into());
            html.push_str(&format!("<tr><td>{name}</td><td>{}</td><td>{}</td><td>{current}</td><td>{}</td><td>{}</td></tr>",s.sequence,s.time,s.time as i128+after as i128,escape(&s.exact_value)));
        }
    }
    html.push_str(&format!("</table><details><summary>Candidate data</summary><pre id=\"candidate\">{}</pre></details></html>",escape(&payload)));
    if html.len() > MAX_ARTIFACT_BYTES {
        return Err(invalid(
            "Report exceeds 1 MiB; choose a field with fewer observations",
        ));
    }
    Ok(CandidateReport {
        html,
        digest,
        offset_us: candidate.offset_us,
    })
}
impl Library {
    pub fn preview_alignment_candidate(
        &self,
        request: &CandidateRequest,
        c: &Control,
    ) -> Result<CandidateReport> {
        let snapshot = self.snapshot(c)?;
        let _interrupt = InterruptGuard::start(&snapshot.conn, c)?;
        render(&build(&snapshot.conn, request, c)?)
    }
    pub fn apply_alignment_candidate(&self, html: &str, digest: &str, c: &Control) -> Result<()> {
        c.check()?;
        if html.len() > MAX_ARTIFACT_BYTES {
            return Err(invalid("Report exceeds 1 MiB"));
        }
        let payload = html
            .split_once("<pre id=\"candidate\">")
            .and_then(|(_, s)| s.split_once("</pre>"))
            .map(|(s, _)| s)
            .ok_or_else(|| invalid("Select an unchanged alignment report"))?;
        let payload = payload
            .replace("&#39;", "'")
            .replace("&quot;", "\"")
            .replace("&gt;", ">")
            .replace("&lt;", "<")
            .replace("&amp;", "&");
        let candidate: Candidate =
            serde_json::from_str(&payload).map_err(|_| invalid("Malformed candidate data"))?;
        let report = render(&candidate)?;
        if report.html != html || report.digest != digest || candidate.version != 1 {
            return Err(invalid(
                "Report or digest changed; use the exact reviewed report and digest",
            ));
        }
        if !self.root.join("catalog.sqlite").is_file() {
            return Err(Error::new(
                "missing_library",
                "Open the existing library used for this preview",
            ));
        }
        self.store_candidate(candidate, payload, true, &sync::Origin::local(), c)
    }
    /// Apply a candidate reviewed on a replica. The server derives it again from the
    /// same inputs and applies it only when that gives the same placement and offset.
    pub(crate) fn replay_alignment_candidate(
        &self,
        payload: &str,
        origin: &sync::Origin,
        c: &Control,
    ) -> Result<()> {
        let candidate: Candidate =
            serde_json::from_str(payload).map_err(|_| invalid("Malformed candidate data"))?;
        if candidate.version != 1 {
            return Err(invalid("Unsupported candidate version"));
        }
        self.store_candidate(candidate, payload.to_owned(), false, origin, c)
    }
    fn store_candidate(
        &self,
        candidate: Candidate,
        payload: String,
        reviewed_here: bool,
        origin: &sync::Origin,
        c: &Control,
    ) -> Result<()> {
        let _life = self.lifecycle(c)?;
        let _writer = self.writer(c)?;
        let conn = self.connect(false, c)?;
        let _interrupt = InterruptGuard::start(&conn, c)?;
        conn.execute_batch("BEGIN")?;
        let (library, revision): (String, i64) = conn.query_row(
            "SELECT id,modified_sequence FROM catalog.library",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if library != candidate.library {
            return Err(invalid("Report belongs to another library"));
        }
        let evidence = if reviewed_here {
            if revision != candidate.revision || fingerprint(&conn, c)? != candidate.fingerprint {
                return Err(Error::new(
                    "stale_candidate",
                    "Catalog changed. Generate and review a new preview",
                ));
            }
            // Validate the supplied interpretation and scoring inputs, never substitute a new candidate.
            if encode(&build(&conn, &candidate.request, c)?)? != encode(&candidate)? {
                return Err(invalid("Candidate does not match its bound inputs"));
            }
            payload.clone()
        } else {
            let current = build(&conn, &candidate.request, c)?;
            if current.target != candidate.target
                || current.reference != candidate.reference
                || current.offset_us != candidate.offset_us
                || current.method != candidate.method
            {
                return Err(Error::new(
                    "stale_candidate",
                    "The shared library's clocks or data changed. Generate and review a new preview",
                ));
            }
            encode(&current)?
        };
        conn.execute("UPDATE catalog.alignments SET offset_us=?,method=?,residual_us=NULL,uncertainty_us=NULL,warning=?,evidence_json=? WHERE source_id=?",params![candidate.offset_us,candidate.method,WARNING,evidence,candidate.target.source])?;
        super::alignment::validate(&conn)?;
        conn.execute_batch("UPDATE catalog.library SET modified_sequence=modified_sequence+1")?;
        sync::record(
            &conn,
            origin,
            &sync::Operation::ApplyAlignmentCandidate {
                candidate_json: payload,
            },
        )?;
        c.check()?;
        conn.execute_batch("COMMIT")?;
        Ok(())
    }
}

pub(crate) fn accepted(conn: &Connection) -> Result<Vec<(Candidate, String)>> {
    let mut statement=conn.prepare("SELECT evidence_json,source_id FROM catalog.alignments WHERE method IN ('manual_offset','manual_event','correlation')")?;
    let mut rows = statement.query([])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let text: String = row.get(0)?;
        let candidate: Candidate = serde_json::from_str(&text)
            .map_err(|_| Error::new("invalid_catalog", "Invalid accepted alignment evidence"))?;
        if candidate.target.source != row.get::<_, String>(1)? {
            return Err(Error::new(
                "invalid_catalog",
                "Accepted alignment evidence belongs to another source",
            ));
        }
        result.push((candidate, text));
    }
    Ok(result)
}
pub(crate) fn association_matches(conn: &Connection, candidate: &Candidate) -> Result<bool> {
    let current = placement(conn, &candidate.target.source)?;
    Ok(current.session == candidate.target.session
        && current.start == candidate.target.start
        && current.end == candidate.target.end
        && placement(conn, &candidate.reference.source)? == candidate.reference)
}
pub(crate) fn validate_accepted(conn: &Connection) -> Result<()> {
    let library: String = conn.query_row("SELECT id FROM catalog.library", [], |r| r.get(0))?;
    for (candidate, _) in accepted(conn)? {
        let current = placement(conn, &candidate.target.source)?;
        let fields: i64 = conn.query_row("SELECT (SELECT count(*) FROM catalog.fields WHERE id=? AND source_id=?) + (SELECT count(*) FROM catalog.fields WHERE id=? AND source_id=?)",params![candidate.request.field,candidate.target.source,candidate.request.reference_field,candidate.reference.source],|r|r.get(0))?;
        if candidate.version != 1
            || candidate.request.source != candidate.target.source
            || candidate.request.reference_source != candidate.reference.source
            || candidate.request.session != candidate.target.session
            || candidate.reference.session != candidate.target.session
            || candidate.reference.method.as_deref() != Some("source_reference")
            || candidate.reference.offset != Some(0)
            || fields != 2
            || candidate.library != library
            || current.offset != Some(candidate.offset_us)
            || current.method.as_deref() != Some(&candidate.method)
            || !association_matches(conn, &candidate)?
            || current.start.checked_add(candidate.offset_us).is_none()
            || current.end.checked_add(candidate.offset_us).is_none()
        {
            return Err(Error::new(
                "invalid_catalog",
                "Accepted alignment does not match its source and reference",
            ));
        }
    }
    Ok(())
}
pub(crate) fn recompute_preserving(conn: &Connection, session: &str, c: &Control) -> Result<()> {
    let previous = accepted(conn)?;
    super::alignment::recompute(conn, session, c)?;
    for (candidate, evidence) in previous {
        if candidate.target.session == session && association_matches(conn, &candidate)? {
            conn.execute("UPDATE catalog.alignments SET offset_us=?,method=?,residual_us=NULL,uncertainty_us=NULL,warning=?,evidence_json=? WHERE source_id=?",params![candidate.offset_us,candidate.method,WARNING,evidence,candidate.target.source])?;
        }
    }
    Ok(())
}
