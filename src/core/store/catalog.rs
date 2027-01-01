//! Durable annotations live at three scopes. Exact trimmed robot name, team and
//! season identify the robot. A session label is unique within that robot.
//! Timing is derived locally and is never part of the editable metadata.
//! The caller wraps each write and its conflict checks in one transaction.
use super::{
    Connection, Entry, Error, MatchLink, Reader, Recording, Remote, Result, UploadStatus, batches,
    derived_id, params, transfer,
};
use duckdb::{OptionalExt, Row};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

mod moves;

#[derive(Serialize)]
pub struct Catalog {
    pub revision: i64,
    pub scouting: Vec<serde_json::Value>,
    pub recordings: HashMap<String, Recording>,
    pub robot_notes: HashMap<String, String>,
    pub devices: Vec<Device>,
    pub entries: Vec<Entry>,
    pub uploads: Vec<UploadStatus>,
    pub cloud: Option<String>,
}

/// A CAN device that the logs could name.
#[derive(Serialize)]
pub struct Device {
    robot_id: String,
    source_label: String,
    device: String,
    name: String,
    recordings: i64,
}

impl Reader {
    /// Read all lists from the same committed snapshot, even during an import or push.
    pub fn catalog(&self, cloud: Option<&Remote>) -> Result<Catalog> {
        let tx = self.conn.unchecked_transaction()?;
        let entries = entries(&tx)?;
        let uploads = match cloud {
            Some(remote) => transfer::current_statuses(&tx, remote, &entries)?,
            None => Vec::new(),
        };
        let recordings = tx
            .prepare(
                "SELECT sha256, source_id, session_id, robot_id, event, match_number,
                observations, start_us, end_us, offset_us, event_code, source_label,
                reference_source_id, alignment_method, residual_us, alignment_warning,
                decoder_revision, declarations, unsupported_frames, out_of_order_frames, recovered_tail, format,
                l.match_key, l.numbered_key, l.problem, l.method, l.error_us, l.speed_difference_us,
                l.wall_delta_us
                FROM sources LEFT JOIN match_links l USING(source_id)",
            )?
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    Recording {
                        source_id: row.get(1)?,
                        source_label: row.get(11)?,
                        session_id: row.get(2)?,
                        robot_id: row.get(3)?,
                        event: row.get(4)?,
                        event_code: row.get(10)?,
                        match_number: row.get(5)?,
                        observations: row.get(6)?,
                        duration_us: row.get::<_, i64>(8)?.saturating_sub(row.get(7)?),
                        offset_us: row.get(9)?,
                        reference_source_id: row.get(12)?,
                        alignment_method: row.get(13)?,
                        residual_us: row.get(14)?,
                        alignment_warning: row.get(15)?,
                        decoder_revision: row.get(16)?,
                        declarations: row.get(17)?,
                        unsupported_frames: row.get(18)?,
                        out_of_order_frames: row.get(19)?,
                        recovered_tail: row.get(20)?,
                        current_revision: if row.get::<_, String>(21)? == "hoot" {
                            batches::HOOT_REV
                        } else { batches::WPILOG_REV },
                        link: MatchLink {
                            match_key: row.get(22)?,
                            numbered_key: row.get(23)?,
                            problem: row.get(24)?,
                            method: row.get(25)?,
                            error_us: row.get(26)?,
                            speed_difference_us: row.get(27)?,
                            wall_delta_us: row.get(28)?,
                        },
                    },
                ))
            })?
            .collect::<duckdb::Result<_>>()?;
        let scouting=tx.prepare("SELECT match_key, sha256, exported_at FROM scout_matches ORDER BY match_key")?
            .query_map([],|row|Ok(serde_json::json!({"match_key":row.get::<_,String>(0)?,"sha256":row.get::<_,String>(1)?,"exported_at":row.get::<_,String>(2)?})))?
            .collect::<duckdb::Result<_>>()?;
        let robot_notes = tx
            .prepare("SELECT robot_id, body FROM robot_notes")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<duckdb::Result<_>>()?;
        let devices = tx
            .prepare(
                "SELECT robot_id, source_label, device, name, recordings FROM devices
                 ORDER BY robot_id, source_label, device, last_recorded_us DESC",
            )?
            .query_map([], |r| {
                Ok(Device {
                    robot_id: r.get(0)?,
                    source_label: r.get(1)?,
                    device: r.get(2)?,
                    name: r.get(3)?,
                    recordings: r.get(4)?,
                })
            })?
            .collect::<duckdb::Result<_>>()?;
        Ok(Catalog {
            robot_notes,
            devices,
            scouting,
            revision: tx.query_row("SELECT revision FROM server_state", [], |r| r.get(0))?,
            recordings,
            entries,
            uploads,
            cloud: cloud.map(|remote| remote.url().to_owned()),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Metadata {
    pub robot: String,
    pub team: Option<i32>,
    pub season: Option<i32>,
    pub session: String,
    pub date: Option<String>,
    pub event: Option<String>,
    pub event_code: Option<String>,
    pub match_number: Option<i64>,
    pub notes: String,
    pub knowledge: String,
}

fn invalid(message: &str) -> Error {
    Error::new("invalid_metadata", message)
}

fn conflict(message: &str) -> Error {
    Error::new("assignment_conflict", message)
}

fn valid_label(s: &str) -> bool {
    !s.is_empty() && s == s.trim() && s.len() <= 256 && !s.chars().any(char::is_control)
}

impl Metadata {
    pub(super) fn ids(&self) -> (String, String) {
        let robot = derived_id(&[
            "native.robot",
            &self.robot,
            &self.team.unwrap_or_default().to_string(),
            &self.season.unwrap_or_default().to_string(),
        ]);
        let session = derived_id(&["native.session", &robot, &self.session]);
        (robot, session)
    }

    fn validate_robot(&self) -> Result<()> {
        if !valid_label(&self.robot) {
            return Err(invalid("Enter a robot name of up to 256 bytes."));
        }
        if self.team.is_some_and(|team| team <= 0)
            || self
                .season
                .is_some_and(|year| !(1900..=9999).contains(&year))
        {
            return Err(invalid(
                "Use a positive team number and a season from 1900 to 9999.",
            ));
        }
        Ok(())
    }

    fn validate(&self, conn: &Connection) -> Result<()> {
        self.validate_robot()?;
        if !valid_label(&self.session) {
            return Err(invalid("Enter a session name of up to 256 bytes."));
        }
        if self
            .event
            .as_deref()
            .is_some_and(|event| !valid_label(event))
            || self.match_number.is_some_and(|number| number < 0)
        {
            return Err(invalid(
                "Check the event name and use a nonnegative match number.",
            ));
        }
        if self
            .event_code
            .as_deref()
            .is_some_and(|code| !super::event::valid_key(code))
        {
            return Err(invalid(
                "Enter an event code with the year, such as 2026txfor.",
            ));
        }
        if let Some(date) = &self.date {
            let valid = date.len() == 10
                && conn.query_row(
                    "SELECT coalesce(CAST(try_cast(? AS DATE) AS VARCHAR) = ?, false)",
                    params![date, date],
                    |r| r.get::<_, bool>(0),
                )?;
            if !valid {
                return Err(invalid("Enter a valid date in YYYY-MM-DD format."));
            }
        }
        if [&self.notes, &self.knowledge]
            .iter()
            .any(|s| s.len() > 65536 || s.contains('\0'))
        {
            return Err(invalid(
                "Limit notes and knowledge to 64 KiB each and remove null characters.",
            ));
        }
        Ok(())
    }
}

// Load overrides only. Event and match values inferred from the log must never
// turn into user-specified overrides when copying a session to another server.
fn session_row(r: &Row<'_>) -> duckdb::Result<Metadata> {
    Ok(Metadata {
        robot: r.get(0)?,
        team: r.get(1)?,
        season: r.get(2)?,
        session: r.get(3)?,
        date: r.get(4)?,
        event: r.get(5)?,
        match_number: r.get(6)?,
        notes: r.get(7)?,
        knowledge: r.get(8)?,
        event_code: r.get(9)?,
    })
}

fn session_metadata(conn: &Connection, session: &str) -> Result<Option<Metadata>> {
    Ok(conn
        .query_row(
            "SELECT r.robot, r.team, r.season, s.session, s.session_date, s.event,
                s.match_number, s.notes, coalesce(k.body, ''), s.event_code
         FROM sessions s JOIN robots r USING(robot_id)
         LEFT JOIN knowledge k USING(session_id) WHERE s.session_id = ?",
            [session],
            session_row,
        )
        .optional()?)
}

const FILES: &str = "SELECT r.robot, r.team, r.season, s.session, s.session_date, s.event,
                s.match_number, s.notes, coalesce(k.body, ''), s.event_code,
                f.sha256, f.filename
         FROM source_files f
         LEFT JOIN alignments a ON a.source_id = f.source_id
         LEFT JOIN sessions s ON s.session_id = a.session_id
         LEFT JOIN robots r ON r.robot_id = s.robot_id
         LEFT JOIN knowledge k ON k.session_id = s.session_id";

pub(super) fn entries(conn: &Connection) -> Result<Vec<Entry>> {
    let mut files = conn.prepare(&format!("{FILES} ORDER BY f.filename, f.sha256"))?;
    Ok(files
        .query_map([], |r| {
            Ok(Entry {
                sha256: r.get(10)?,
                filename: r.get(11)?,
                metadata: session_row(r)?,
            })
        })?
        .collect::<duckdb::Result<_>>()?)
}

pub(super) fn defaults(conn: &Connection, new: Metadata) -> Result<Metadata> {
    new.validate(conn)?;
    let (_, session_id) = new.ids();
    Ok(session_metadata(conn, &session_id)?.unwrap_or(new))
}

pub(super) fn read(conn: &Connection, source: &str) -> Result<Metadata> {
    conn.query_row(
        &format!("{FILES} WHERE f.source_id = ?"),
        [source],
        session_row,
    )
    .optional()?
    .ok_or_else(|| Error::new("not_found", "Log not found. Refresh the list of logs."))
}

pub(super) fn check(conn: &Connection, meta: &Metadata) -> Result<()> {
    meta.validate(conn)?;
    let (_, session) = meta.ids();
    if let Some(existing) = session_metadata(conn, &session)?
        && (existing.date != meta.date
            || existing.event != meta.event
            || existing.event_code != meta.event_code
            || existing.match_number != meta.match_number
            || existing.notes != meta.notes
            || existing.knowledge != meta.knowledge)
    {
        return Err(conflict(
            "This session has different details. Review the session before uploading.",
        ));
    }
    Ok(())
}

pub(super) fn insert(conn: &Connection, source: &str, meta: &Metadata) -> Result<()> {
    check(conn, meta)?;
    let session = ensure_session(conn, meta)?;
    conn.execute(
        "INSERT INTO alignments (source_id,session_id) VALUES (?, ?)",
        params![source, session],
    )?;
    Ok(())
}

fn ensure_session(conn: &Connection, meta: &Metadata) -> Result<String> {
    let (robot, session) = meta.ids();
    conn.execute(
        "INSERT INTO robots VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING",
        params![robot, meta.robot, meta.team, meta.season],
    )?;
    if conn.execute(
        "INSERT INTO sessions (session_id,robot_id,session,event,match_number,session_date,notes,event_code)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
        params![
            session,
            robot,
            meta.session,
            meta.event,
            meta.match_number,
            meta.date,
            meta.notes,
            meta.event_code
        ],
    )? == 1
    {
        conn.execute(
            "INSERT INTO knowledge VALUES (?, ?)",
            params![session, meta.knowledge],
        )?;
    }
    Ok(session)
}

pub(super) fn edit(conn: &Connection, source: &str, meta: &Metadata) -> Result<()> {
    meta.validate(conn)?;
    let old = read(conn, source)?;
    let (_, session) = meta.ids();
    if old.robot != meta.robot
        || old.team != meta.team
        || old.season != meta.season
        || old.session != meta.session
    {
        return Err(conflict(
            "Editing a log cannot change its robot or session. Refresh the list of logs.",
        ));
    }
    conn.execute(
        "UPDATE sessions SET session_date=?, event=?, match_number=?, notes=?, event_code=? WHERE session_id=?",
        params![
            meta.date,
            meta.event,
            meta.match_number,
            meta.notes,
            meta.event_code,
            session
        ],
    )?;
    conn.execute(
        "UPDATE knowledge SET body=? WHERE session_id=?",
        params![meta.knowledge, session],
    )?;
    Ok(())
}
