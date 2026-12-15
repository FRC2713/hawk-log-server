use crate::core::{
    Control, Error, Library, Result,
    query::{Limits, QueryResult},
};
use serde_json::Value;

#[derive(Clone, Debug)]
pub struct Robot {
    pub id: String,
    pub name: String,
    pub season: String,
    pub team: String,
}
impl Robot {
    pub fn label(&self) -> String {
        format!("{} / {}", self.name, self.season)
    }
}
#[derive(Clone, Debug)]
pub struct Session {
    pub id: String,
    pub robot: String,
    pub kind: String,
    pub event: String,
    pub number: String,
    pub match_type: String,
    pub name: String,
    pub tags: Vec<String>,
    pub explicit_name: bool,
}
impl Session {
    pub fn title(&self) -> String {
        crate::core::names::session_title(
            &self.kind,
            &self.match_type,
            &self.number,
            &self.name,
            self.explicit_name,
        )
    }

    pub fn group(&self) -> &str {
        if self.kind == "match" {
            &self.event
        } else {
            "Practice"
        }
    }
}
#[derive(Clone, Debug)]
pub struct Source {
    pub id: String,
    pub session: String,
    pub recording: String,
    pub original: String,
    pub retained: String,
    pub bytes: u64,
    pub observations: String,
    pub hash: String,
    pub decoder: String,
    pub provenance: Vec<(String, String)>,
}
impl Source {
    pub fn filename(&self) -> &str {
        self.original
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&self.original)
    }
}
#[derive(Clone, Debug)]
pub struct Field {
    pub entry: String,
    pub lifecycle: String,
    pub id: String,
    pub robot: String,
    pub source: String,
    pub name: String,
    pub declared: String,
    pub column: String,
    pub metadata: String,
    pub raw_relation: String,
    pub logical_type: String,
}
#[derive(Clone, Default)]
pub struct Catalog {
    pub robots: Vec<Robot>,
    pub sessions: Vec<Session>,
    pub sources: Vec<Source>,
    pub fields: Vec<Field>,
    pub signals: Vec<crate::core::mappings::Signal>,
    pub snapshot: String,
    pub names: Option<crate::core::names::Discovery>,
    /// Present when this library is a copy of a shared library.
    pub sync: Option<SyncSummary>,
}

#[derive(Clone)]
pub struct SyncSummary {
    pub status: crate::core::sync::SyncStatus,
    pub problems: Vec<crate::core::sync::SyncProblem>,
}

impl Catalog {
    pub fn load(library: &Library, control: &Control) -> Result<Self> {
        if library.root.join("reset-in-progress").try_exists()? {
            return Err(Error::new(
                "reset_failed",
                "Library deletion did not finish. Choose Delete library to finish deleting it.",
            ));
        }
        if !library.root.join("catalog.sqlite").exists() {
            return Ok(Self::default());
        }
        let snapshot = library.snapshot(control)?;
        let read = |sql: &str| -> Result<QueryResult> {
            let r = snapshot.execute(
                sql,
                Limits {
                    rows: 1_000_000,
                    bytes: 64 * 1024 * 1024,
                },
                control,
            )?;
            if !r.complete {
                return Err(Error::new(
                    "catalog_limit",
                    "Catalog is too large to display completely. Use CLI discovery to inspect it.",
                ));
            }
            Ok(r)
        };
        let robots =
            read("SELECT id,name,season,team FROM catalog.robots ORDER BY created_sequence DESC")?
                .rows
                .into_iter()
                .map(|r| Robot {
                    id: text(&r[0]),
                    name: text(&r[1]),
                    season: text(&r[2]),
                    team: text(&r[3]),
                })
                .collect();
        let session_rows = read(&format!(
            "{} ORDER BY s.modified_sequence DESC",
            crate::core::storage::sessions_selection()
        ))?;
        let sessions = session_rows
            .rows
            .into_iter()
            .map(|row| -> Result<Session> {
                Ok(Session {
                    id: text(&row[0]),
                    robot: text(&row[1]),
                    kind: text(&row[2]),
                    event: text(&row[3]),
                    number: text(&row[4]),
                    match_type: text(&row[5]),
                    name: text(&row[6]),
                    tags: serde_json::from_str(row[8].as_str().unwrap_or("[]"))
                        .map_err(|e| Error::new("catalog_metadata", e))?,
                    explicit_name: row[9].as_bool().unwrap_or(false),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let source_rows = read(
            "SELECT s.id, r.session_id, s.recording_id, s.original_path,
                    f.retained_path, f.byte_length, s.observations, s.sha256, s.decoder,
                    s.format_version, s.revision, s.modified_sequence, s.publication_token,
                    coalesce((SELECT CASE a.method WHEN 'source_reference' THEN 'Local reference' WHEN 'clock_anchor' THEN 'Clock anchors' WHEN 'state_transitions' THEN 'Repeated transitions' WHEN 'manual_offset' THEN 'Manual offset' WHEN 'manual_event' THEN 'Manual event' WHEN 'correlation' THEN 'Correlation' ELSE 'Unknown alignment' END || CASE WHEN a.offset_us IS NOT NULL THEN ' (' || a.offset_us || ' us)' || CASE WHEN a.warning<>'' THEN ': ' || a.warning ELSE '' END ELSE ': ' || a.warning END FROM catalog.alignments a WHERE a.source_id=s.id),'Unknown alignment'),
                    ref.method, ref.version
             FROM catalog.sources s JOIN catalog.files f USING(sha256) JOIN catalog.recordings r ON s.recording_id=r.id
             LEFT JOIN catalog.session_references ref ON ref.session_id=r.session_id AND ref.source_id=s.id",
        )?;
        let provenance = read("SELECT source_id, format, run_directory, relative_path, bus, header_json, diagnostics_json FROM catalog.source_provenance")?.rows;
        let provenance: std::collections::HashMap<_, Vec<(String, String)>> = provenance
            .into_iter()
            .map(|row| {
                (
                    text(&row[0]),
                    [
                        "Source format",
                        "Run directory",
                        "Run relative path",
                        "Bus",
                        "Recorded header",
                        "Decode diagnostics",
                    ]
                    .into_iter()
                    .zip(row.iter().skip(1))
                    .map(|(label, value)| (label.to_owned(), text(value)))
                    .collect(),
                )
            })
            .collect();
        let sources = source_rows
            .rows
            .into_iter()
            .map(|row| Source {
                id: text(&row[0]),
                session: text(&row[1]),
                recording: text(&row[2]),
                original: text(&row[3]),
                retained: text(&row[4]),
                bytes: text(&row[5]).parse().unwrap_or(0),
                observations: text(&row[6]),
                hash: text(&row[7]),
                decoder: text(&row[8]),
                provenance: [
                    "Format version",
                    "Source revision",
                    "Modified sequence",
                    "Publication token",
                    "Alignment",
                    "Reference method",
                    "Reference version",
                ]
                .into_iter()
                .zip(row.iter().skip(9))
                .map(|(label, value)| (label.to_owned(), text(value)))
                .chain(
                    provenance
                        .get(&text(&row[0]))
                        .into_iter()
                        .flatten()
                        .cloned(),
                )
                .collect(),
            })
            .collect();
        let field_rows = read(&format!(
            "{} ORDER BY name, source_id",
            crate::core::storage::fields_selection()
        ))?;
        let fields = field_rows
            .rows
            .into_iter()
            .map(|row| Field {
                entry: text(&row[3]),
                lifecycle: text(&row[4]),
                id: text(&row[0]),
                robot: text(&row[1]),
                source: text(&row[2]),
                name: text(&row[5]),
                declared: text(&row[6]),
                column: text(&row[7]),
                metadata: text(&row[8]),
                logical_type: text(&row[9]),
                raw_relation: text(&row[10]),
            })
            .collect();
        let status = library.sync_status(control)?;
        let sync = if status.copy {
            Some(SyncSummary {
                problems: library.sync_problems(control)?,
                status,
            })
        } else {
            None
        };
        Ok(Self {
            sync,
            robots,
            sources,
            sessions,
            fields,
            signals: snapshot.signals(None, control)?,
            names: Some(snapshot.readable_names(None, control)?),
            snapshot: snapshot.snapshot_id.clone(),
        })
    }
    pub fn robot(&self, id: &str) -> Option<&Robot> {
        self.robots.iter().find(|r| r.id == id)
    }
    pub fn session(&self, id: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }
    pub fn sources_for<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Source> {
        self.sources.iter().filter(move |s| s.session == id)
    }
    pub fn robot_label(&self, id: &str) -> String {
        let Some(robot) = self.robot(id) else {
            return id.to_owned();
        };
        if self
            .robots
            .iter()
            .filter(|other| other.name == robot.name && other.season == robot.season)
            .count()
            > 1
        {
            let mut length = robot.id.len().min(8);
            while length < robot.id.len()
                && self
                    .robots
                    .iter()
                    .any(|other| other.id != robot.id && other.id.starts_with(&robot.id[..length]))
            {
                length += 1;
            }
            format!("{} ({})", robot.label(), &robot.id[..length])
        } else {
            robot.label()
        }
    }
    pub fn matching_sessions(&self, search: &str) -> Vec<&Session> {
        self.sessions
            .iter()
            .filter(|session| {
                let robot = self.robot(&session.robot);
                let robot_text = robot
                    .map(|r| {
                        vec![
                            r.id.clone(),
                            r.name.clone(),
                            r.season.clone(),
                            r.team.clone(),
                        ]
                    })
                    .unwrap_or_default();
                crate::core::storage::session_matches(
                    search,
                    &robot_text,
                    &session.kind,
                    &session.event,
                    &session.number,
                    &session.match_type,
                    &session.name,
                    &session.tags,
                )
            })
            .collect()
    }
    pub fn matching_fields(&self, session_id: &str, all_robot: bool, search: &str) -> Vec<&Field> {
        let Some(session) = self.session(session_id) else {
            return vec![];
        };
        let search = search.trim().to_lowercase();
        self.fields
            .iter()
            .filter(|field| {
                field.robot == session.robot
                    && (all_robot
                        || self
                            .sources_for(session_id)
                            .any(|source| source.id == field.source))
                    && (field.name.to_lowercase().contains(&search)
                        || field.declared.to_lowercase().contains(&search))
            })
            .collect()
    }
}
impl Field {
    pub fn key(&self) -> (String, String) {
        (self.source.clone(), self.id.clone())
    }
}
pub fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        _ => v.to_string(),
    }
}
pub fn field_sql(catalog: &Catalog, field: &Field) -> Option<String> {
    catalog.names.as_ref()?.raw_sample_sql(&field.id)
}
pub fn session_sql(catalog: &Catalog, session: &Session) -> Option<String> {
    catalog.names.as_ref()?.session_sql(&session.id)
}
pub fn bytes_label(bytes: u64) -> String {
    let n = bytes as f64;
    if n >= 1_073_741_824.0 {
        format!("{:.1} GiB", n / 1_073_741_824.0)
    } else if n >= 1_048_576.0 {
        format!("{:.1} MiB", n / 1_048_576.0)
    } else {
        format!("{:.1} KiB", n / 1024.0)
    }
}

/// Formatting uses UTC explicitly; this does not infer a log's recorded date.
pub fn utc_timestamp() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (year, month, day) = civil_date((seconds / 86400) as i64);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60
    )
}
pub fn current_year() -> i32 {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 86400;
    civil_date(days as i64).0
}
fn civil_date(days: i64) -> (i32, u32, u32) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (year as i32, month as u32, day as u32)
}
