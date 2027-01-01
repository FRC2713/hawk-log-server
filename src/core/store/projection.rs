//! Construct editable SQL against the current catalog. No view DDL or saved offsets.
use super::*;
use std::collections::HashSet;

pub const MAX_QUERY_FIELDS: usize = 10;

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Timestamps {
    First,
    #[default]
    Any,
}

#[derive(Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryClock {
    #[default]
    Log,
    Match,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuerySelection {
    pub field_ids: Vec<String>,
    #[serde(default)]
    pub timestamps: Timestamps,
    #[serde(default = "default_carry")]
    pub carry: bool,
    #[serde(default)]
    pub allow_multiple_sources: bool,
    #[serde(default)]
    pub clock: QueryClock,
}

fn default_carry() -> bool {
    true
}

#[derive(Serialize)]
pub struct BuiltQuery {
    pub sql: String,
    pub clock: &'static str,
    /// With the match clock, its expected error and any doubt about the link.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub link: Option<MatchClock>,
    pub columns: Vec<BuiltColumn>,
    pub snapshot_id: String,
}

#[derive(Serialize)]
pub struct MatchClock {
    pub match_key: String,
    pub match_error_us: i64,
    pub match_problem: Option<String>,
    #[serde(skip)]
    start_us: i64,
    #[serde(skip)]
    rate: f64,
}

impl MatchClock {
    pub fn match_time(&self, source_us: i64) -> i64 {
        ((source_us - self.start_us) as f64 * self.rate).round() as i64
    }

    pub fn source_time(&self, match_us: i64) -> i64 {
        self.start_us + (match_us as f64 / self.rate).round() as i64
    }
}

/// A value column of the generated SQL. The unit is null when the log states none.
#[derive(Serialize)]
pub struct BuiltColumn {
    pub name: String,
    pub declared_type: String,
    pub unit: Option<String>,
}

struct Signal {
    source: String,
    session: String,
    offset: Option<i64>,
    name: String,
    kind: String,
    unit: Option<String>,
}

impl Reader {
    /// How one log's time relates to its match video.
    pub fn match_clock(&self, source: &str) -> Result<MatchClock> {
        let link = self
            .conn
            .query_row(
                "SELECT match_key, match_error_us, match_problem, match_start_us, match_rate
                 FROM sources WHERE source_id=?",
                [source],
                |r| {
                    let start_us: Option<i64> = r.get(3)?;
                    Ok(match start_us {
                        Some(start_us) => Some(MatchClock {
                            match_key: r.get(0)?,
                            match_error_us: r.get(1)?,
                            match_problem: r.get(2)?,
                            start_us,
                            rate: r.get(4)?,
                        }),
                        None => None,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| {
                Error::new(
                    "not_found",
                    format!("No log has ID '{source}'. Use source_id from discover."),
                )
            })?;
        link.ok_or_else(|| {
            Error::new(
                "unaligned",
                "This log has no match video time. Check match_status and match_problem in sources, or use the log's own time.",
            )
        })
    }

    pub fn build_query(&self, selection: QuerySelection) -> Result<BuiltQuery> {
        let QuerySelection {
            field_ids,
            timestamps,
            carry,
            allow_multiple_sources,
            clock: time,
        } = selection;
        if !(1..=MAX_QUERY_FIELDS).contains(&field_ids.len())
            || field_ids.iter().collect::<HashSet<_>>().len() != field_ids.len()
        {
            return Err(Error::new(
                "invalid_arguments",
                format!("Choose 1 to {MAX_QUERY_FIELDS} different fields."),
            ));
        }
        let tx = self.conn.unchecked_transaction()?;
        let version: i64 = tx.query_row("SELECT revision FROM server_state", [], |r| r.get(0))?;
        let mut stmt = tx.prepare(
            "SELECT f.source_id, s.session_id, s.offset_us, f.name, f.declared_type, f.metadata
             FROM fields f JOIN sources s USING (source_id) WHERE f.field_id = ?",
        )?;
        let mut signals = Vec::new();
        for id in &field_ids {
            let signal = stmt
                .query_row([id], |r| {
                    Ok(Signal {
                        source: r.get(0)?,
                        session: r.get(1)?,
                        offset: r.get(2)?,
                        name: r.get(3)?,
                        kind: r.get(4)?,
                        unit: r.get::<_, Option<String>>(5)?.and_then(|m| unit(&m)),
                    })
                })
                .optional()?
                .ok_or_else(|| {
                    Error::new(
                        "not_found",
                        format!("No field has ID '{id}'. Use field_id from find_fields."),
                    )
                })?;
            signals.push(signal);
        }
        let first = &signals[0];
        if signals.iter().any(|s| s.session != first.session) {
            return Err(Error::new(
                "invalid_arguments",
                "Choose fields from a single session. Each session has its own clock.",
            ));
        }
        let multiple = signals.iter().any(|s| s.source != first.source);
        if multiple && !allow_multiple_sources {
            return Err(Error::new(
                "multiple_sources",
                "Choose fields from one log or set allow_multiple_sources to true to compare aligned logs.",
            ));
        }
        if multiple && signals.iter().any(|s| s.offset.is_none()) {
            return Err(Error::new(
                "unaligned",
                "These logs have no shared clock. Choose fields from one log or use aligned logs in this session.",
            ));
        }
        // Each field ID identifies exactly one declaration in one file. Grouping
        // across sources is safe only in the shared clock of this one session.
        let (base, scope) = if multiple {
            (
                "session_time_us",
                format!(
                    "session_id = {} AND session_time_us IS NOT NULL",
                    literal(&first.session)
                ),
            )
        } else {
            (
                "source_time_us",
                format!("source_id = {}", literal(&first.source)),
            )
        };
        let link = match time {
            QueryClock::Log => None,
            QueryClock::Match => Some(self.match_clock(&first.source)?),
        };
        // Literal numbers keep the time filter on the samples themselves.
        let (clock, tick) = match &link {
            None => (base, base.to_owned()),
            Some(link) => {
                let start = if multiple {
                    link.start_us + first.offset.unwrap_or_default()
                } else {
                    link.start_us
                };
                (
                    "match_time_us",
                    format!(
                        "CAST(round(({base} - ({start})) * {}) AS BIGINT) AS match_time_us",
                        link.rate
                    ),
                )
            }
        };
        let ids: Vec<_> = field_ids.iter().map(|id| literal(id)).collect();
        let mut names = HashSet::from([clock.to_string()]);
        let mut columns = Vec::new();
        let mut ticks = Vec::new();
        let mut projection = Vec::new();
        let anchor = matches!(timestamps, Timestamps::First);
        let mut window = false;
        for (i, signal) in signals.iter().enumerate() {
            let col = format!("v{}", i + 1);
            let payload = payload_column(&signal.kind);
            ticks.push(format!(
                "arg_max({payload}, CASE WHEN field_id = {} THEN source_sequence END) AS {col}",
                ids[i]
            ));
            let held = carry && signals.len() > 1 && (!anchor || i != 0);
            let name = column_name(&signal.name, &mut names);
            let alias = format!("\"{}\"", name.replace('"', "\"\""));
            if held {
                window = true;
                projection.push(format!("last_value({col} IGNORE NULLS) OVER w AS {alias}"));
            } else {
                projection.push(format!("{col} AS {alias}"));
            }
            columns.push(BuiltColumn {
                name,
                declared_type: signal.kind.clone(),
                unit: signal.unit.clone(),
            });
        }
        let mut tail = String::new();
        if window {
            tail.push_str(&format!("\n  WINDOW w AS (ORDER BY {clock})"));
        }
        if anchor && signals.len() > 1 {
            // Keep companion-only ticks until after last_value has seen them.
            let filter = if window { "QUALIFY" } else { "WHERE" };
            tail.push_str(&format!("\n  {filter} ticks.v1 IS NOT NULL"));
        }
        let sql = format!(
            "WITH ticks AS (\n  SELECT {tick},\n    {}\n  FROM records\n  WHERE {scope}\n    AND field_id IN ({})\n  GROUP BY 1\n), readings AS (\n  SELECT {clock},\n    {}\n  FROM ticks{tail}\n)\nSELECT * FROM readings\nORDER BY {clock}\nLIMIT 100",
            ticks.join(",\n    "),
            ids.join(", "),
            projection.join(",\n    ")
        );
        Ok(BuiltQuery {
            sql,
            clock,
            link,
            columns,
            snapshot_id: version.to_string(),
        })
    }
}

/// WPILogs state `unit` and Hoot logs state `units`. Other metadata can be any text.
fn unit(metadata: &str) -> Option<String> {
    let metadata: serde_json::Value = serde_json::from_str(metadata).ok()?;
    ["unit", "units"]
        .iter()
        .find_map(|key| metadata[key].as_str())
        .filter(|unit| !unit.is_empty())
        .map(str::to_owned)
}

// Aliases are local to the query. DuckDB compares identifiers case-insensitively.
fn column_name(raw: &str, used: &mut HashSet<String>) -> String {
    let base: String = raw.chars().filter(|c| !c.is_control()).take(80).collect();
    let base = if base.trim().is_empty() {
        "field"
    } else {
        base.trim()
    };
    let mut name = base.to_owned();
    let mut suffix = 1;
    while !used.insert(name.to_ascii_lowercase()) {
        suffix += 1;
        name = format!("{base}_{suffix}");
    }
    name
}
