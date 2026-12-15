//! Durable readable names. All writes run inside the catalog writer transaction.
use super::*;
use duckdb::{Connection, OptionalExt, params};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub(crate) const SCHEMA: &str = "CREATE TABLE catalog.name_bindings (kind VARCHAR, scope VARCHAR, entity_id VARCHAR, stable_key VARCHAR, preferred VARCHAR, revision BIGINT); CREATE TABLE catalog.name_aliases (kind VARCHAR, scope VARCHAR, entity_id VARCHAR, name VARCHAR, folded VARCHAR); CREATE TABLE catalog.signal_name_reservations (robot_id VARCHAR, signal_id VARCHAR, name VARCHAR, folded VARCHAR);";
const METADATA: &[&str] = &[
    "robot_key",
    "robot_name",
    "session_key",
    "session_name",
    "source_key",
    "source_time_us",
    "source_sequence",
    "session_time_us",
];
/// The origin column that `signals` publishes for every signal.
pub(crate) const ORIGIN_TIME: &str = "_origin_time_us";
pub(crate) const SUFFIXES: &[&str] = &[
    "",
    "_origin_field_id",
    "_origin_source_id",
    "_origin_sequence",
    "_origin_time_us",
    "_origin_session_time_us",
];

pub fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
pub fn session_title(
    kind: &str,
    match_type: &str,
    number: &str,
    name: &str,
    explicit: bool,
) -> String {
    if kind == "match" {
        format!(
            "{} {number}",
            match match_type {
                "2" => "Qualification",
                "3" => "Elimination",
                _ => "Match",
            }
        )
    } else if explicit {
        name.to_owned()
    } else {
        name.strip_suffix(".wpilog").unwrap_or(name).to_owned()
    }
}
/// The title of session `s`. Callers add [`practice_join`] as `m`.
pub(crate) const SESSION_TITLE_SQL: &str = "CASE WHEN s.kind='match' THEN (CASE s.match_type WHEN 2 THEN 'Qualification' WHEN 3 THEN 'Elimination' ELSE 'Match' END)||' '||CAST(s.match_number AS VARCHAR) WHEN m.session_id IS NOT NULL THEN s.name WHEN ends_with(s.name,'.wpilog') THEN left(s.name,length(s.name)-7) ELSE s.name END";

/// A join rather than a correlated subquery, so a view's unused columns are never computed.
pub(crate) fn practice_join(prefix: &str) -> String {
    format!(
        " LEFT JOIN (SELECT DISTINCT session_id FROM {prefix}catalog.practice_metadata) m ON m.session_id=s.id"
    )
}
/// Keep the recorded spelling. Published names are always quoted, so only
/// control characters, surrounding spaces and overlong names need handling.
fn normalize(value: &str, kind: &str) -> String {
    let name: String = value
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(256)
        .collect();
    match name.trim_end() {
        "" => kind.to_owned(),
        name => name.to_owned(),
    }
}
/// Include retired raw names and active canonical names and all origin columns.
pub(crate) fn column_reservations(
    conn: &Connection,
    robot: &str,
    exclude: Option<&str>,
) -> Result<HashSet<String>> {
    let mut names: HashSet<String> = METADATA.iter().map(|s| s.to_string()).collect();
    for name in conn
        .prepare("SELECT folded FROM catalog.name_aliases WHERE kind='field' AND scope=?")?
        .query_map([robot], |r| r.get::<_, String>(0))?
    {
        let name = name?;
        for suffix in SUFFIXES {
            names.insert(format!("{name}{suffix}"));
        }
    }
    for row in conn
        .prepare("SELECT signal_id,folded FROM catalog.signal_name_reservations WHERE robot_id=?")?
        .query_map([robot], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
    {
        let (signal, name) = row?;
        if exclude == Some(signal.as_str()) {
            continue;
        }
        for suffix in SUFFIXES {
            names.insert(format!("{name}{suffix}"));
        }
    }
    for signal in mappings::read_signals(conn, Some(robot))? {
        if exclude == Some(signal.id.as_str()) {
            continue;
        }
        for name in std::iter::once(signal.name).chain(signal.aliases) {
            for suffix in SUFFIXES {
                names.insert(format!("{name}{suffix}").to_ascii_lowercase());
            }
        }
    }
    for column in conn
        .prepare("SELECT DISTINCT column_name FROM catalog.fields WHERE robot_id=?")?
        .query_map([robot], |r| r.get::<_, String>(0))?
    {
        for suffix in SUFFIXES {
            names.insert(
                format!(
                    "{}{suffix}",
                    column.as_ref().map_err(|e| Error::new("database", e))?
                )
                .to_ascii_lowercase(),
            );
        }
    }
    Ok(names)
}
#[derive(Default)]
struct Allocation {
    pending: Vec<(String, String, String, String)>,
    bound: HashSet<(String, String)>,
    reserved: HashMap<(String, String), HashSet<String>>,
}
fn allocate(
    conn: &Connection,
    allocations: &mut Allocation,
    kind: &str,
    scope: &str,
    entity: &str,
    candidates: &[String],
) -> Result<()> {
    let identity = (kind.to_owned(), entity.to_owned());
    if allocations.bound.contains(&identity) {
        return Ok(());
    }
    let namespace = (kind.to_owned(), scope.to_owned());
    if !allocations.reserved.contains_key(&namespace) {
        let mut used: HashSet<String> = conn
            .prepare("SELECT folded FROM catalog.name_aliases WHERE kind=? AND scope=?")?
            .query_map(params![kind, scope], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        if kind == "field" {
            used.extend(column_reservations(conn, scope, None)?);
        }
        allocations.reserved.insert(namespace.clone(), used);
    }
    let used = allocations.reserved.get_mut(&namespace).unwrap();
    let candidates: Vec<_> = candidates.iter().map(|s| normalize(s, kind)).collect();
    // DuckDB identifiers are case-insensitive, so collisions compare folded names.
    let available = |name: &str| {
        let folded = name.to_ascii_lowercase();
        if kind == "field" {
            SUFFIXES
                .iter()
                .all(|suffix| !used.contains(&format!("{folded}{suffix}")))
        } else {
            !used.contains(&folded)
        }
    };
    let mut chosen = candidates.iter().find(|s| available(s)).cloned();
    if chosen.is_none() {
        let base = &candidates[0];
        let mut i = 2;
        loop {
            let candidate = format!("{base}_{i}");
            if available(&candidate) {
                chosen = Some(candidate);
                break;
            }
            i += 1;
        }
    }
    let name = chosen.unwrap();
    allocations.pending.push((
        kind.to_owned(),
        scope.to_owned(),
        entity.to_owned(),
        name.clone(),
    ));
    let folded = name.to_ascii_lowercase();
    if kind == "field" {
        for suffix in SUFFIXES {
            used.insert(format!("{folded}{suffix}"));
        }
    } else {
        used.insert(folded);
    }
    allocations.bound.insert(identity);
    Ok(())
}
impl Allocation {
    fn flush(self, conn: &Connection) -> Result<()> {
        let mut bindings = conn.appender_to_catalog_and_db("name_bindings", "lake", "catalog")?;
        let mut aliases = conn.appender_to_catalog_and_db("name_aliases", "lake", "catalog")?;
        for (kind, scope, entity, name) in self.pending {
            bindings.append_row(params![kind, scope, entity, name, name, 1])?;
            aliases.append_row(params![
                kind,
                scope,
                entity,
                name,
                name.to_ascii_lowercase()
            ])?;
        }
        bindings.flush()?;
        aliases.flush()?;
        Ok(())
    }
}

/// Join the non-empty parts of a qualified name candidate.
fn qualified(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("_")
}

pub(crate) fn publish_import(
    conn: &Connection,
    robot: &str,
    session: &str,
    source: &str,
    fields: &[(String, Vec<String>)],
    c: &Control,
) -> Result<()> {
    let mut allocations = Allocation::default();
    let bound: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM catalog.name_bindings WHERE kind='session' AND entity_id=?)",
        [session],
        |r| r.get(0),
    )?;
    if !bound {
        let (title, event): (String, String) = conn.query_row(
            &format!(
                "SELECT {SESSION_TITLE_SQL},coalesce(s.event,'') FROM catalog.sessions s{} WHERE id=?",
                practice_join("lake.")
            ),
            [session],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        allocate(
            conn,
            &mut allocations,
            "session",
            robot,
            session,
            &[title.clone(), qualified(&[&event, &title])],
        )?;
    }
    let (path,decoder,bus): (String,String,String) = conn.query_row("SELECT s.original_path,s.decoder,coalesce(p.bus,'') FROM catalog.sources s LEFT JOIN catalog.source_provenance p ON p.source_id=s.id WHERE s.id=?", [source], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    let filename = path.rsplit(['/', '\\']).next().unwrap_or(&path);
    let stem = filename.rsplit_once('.').map_or(filename, |s| s.0);
    allocate(
        conn,
        &mut allocations,
        "source",
        session,
        source,
        &[stem.to_owned(), qualified(&[stem, &decoder, &bus])],
    )?;
    for (id, candidates) in fields {
        c.check()?;
        allocate(conn, &mut allocations, "field", robot, id, candidates)?;
    }
    allocations.flush(conn)
}

/// Record canonical names as reservations, even if a later mapping edit removes them.
pub(crate) fn reserve_signals(conn: &Connection) -> Result<()> {
    let mut reserved: HashSet<(String, String, String)> = conn
        .prepare("SELECT robot_id,signal_id,folded FROM catalog.signal_name_reservations")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<std::result::Result<_, _>>()?;
    for signal in mappings::read_signals(conn, None)? {
        for name in std::iter::once(signal.name).chain(signal.aliases) {
            let folded = name.to_ascii_lowercase();
            if reserved.insert((signal.robot_id.clone(), signal.id.clone(), folded.clone())) {
                conn.execute(
                    "INSERT INTO catalog.signal_name_reservations VALUES (?,?,?,?)",
                    params![signal.robot_id, signal.id, name, folded],
                )?;
            }
        }
    }
    Ok(())
}

/// Allocate newly published identities in deterministic catalog order.
pub(crate) fn publish_robot(
    conn: &Connection,
    robot: &str,
    name: &str,
    season: i32,
    team: Option<i32>,
) -> Result<()> {
    let mut candidates = vec![name.to_owned(), format!("{name}_{season}")];
    if let Some(team) = team {
        candidates.push(format!("{name}_{season}_{team}"));
    }
    let mut allocations = Allocation::default();
    allocate(conn, &mut allocations, "robot", "", robot, &candidates)?;
    allocations.flush(conn)
}

/// Name hand-built fixture entities with the same rules robot creation and import use.
#[cfg(test)]
pub(crate) fn publish(conn: &Connection, c: &Control) -> Result<()> {
    storage::validate_raw_columns(conn)?;
    reserve_signals(conn)?;
    let bound = |kind: &str| -> Result<HashSet<String>> {
        Ok(conn
            .prepare("SELECT entity_id FROM catalog.name_bindings WHERE kind=?")?
            .query_map([kind], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?)
    };
    let robots = bound("robot")?;
    let unbound = conn
        .prepare("SELECT id,name,season,team FROM catalog.robots ORDER BY created_sequence,id")?
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i32>(2)?,
                r.get::<_, Option<i32>>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (id, name, season, team) in unbound.into_iter().filter(|r| !robots.contains(&r.0)) {
        publish_robot(conn, &id, &name, season, team)?;
    }
    let (sources, fields) = (bound("source")?, bound("field")?);
    let unbound = conn
        .prepare("SELECT s.id,s.robot_id,r.session_id FROM catalog.sources s JOIN catalog.recordings r ON r.id=s.recording_id ORDER BY s.robot_id,r.session_id,s.modified_sequence,s.id")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (source, robot, session) in unbound.into_iter().filter(|s| !sources.contains(&s.0)) {
        c.check()?;
        let added = conn
            .prepare("SELECT f.id,f.name FROM catalog.fields f JOIN catalog.raw_columns o ON o.field_id=f.id AND o.robot_id=f.robot_id WHERE f.source_id=? ORDER BY o.ordinal,f.id")?
            .query_map([&source], |r| Ok((r.get::<_, String>(0)?, vec![r.get::<_, String>(1)?])))?
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|(id, _)| !fields.contains(id))
            .collect::<Vec<_>>();
        publish_import(conn, &robot, &session, &source, &added, c)?;
    }
    Ok(())
}

pub(crate) fn validate(conn: &Connection) -> Result<()> {
    let invalid = || {
        Error::new(
            "invalid_names",
            "Readable name bindings are inconsistent; restore a valid backup",
        )
    };
    // Read every relationship in one statement so connection-time validation also
    // has one snapshot. Avoid planning a correlated subquery for every invariant.
    let mut statement=conn.prepare("SELECT 'binding' AS row_kind,kind,scope,entity_id,stable_key AS name,preferred AS other,revision FROM catalog.name_bindings
        UNION ALL SELECT 'alias',kind,scope,entity_id,name,folded,NULL FROM catalog.name_aliases
        UNION ALL SELECT 'reservation','signal',robot_id,signal_id,name,folded,NULL FROM catalog.signal_name_reservations
        UNION ALL SELECT 'identity','robot','',id,NULL,NULL,NULL FROM catalog.robots
        UNION ALL SELECT 'identity','session',robot_id,id,NULL,NULL,NULL FROM catalog.sessions
        UNION ALL SELECT 'identity','source',r.session_id,s.id,NULL,NULL,NULL FROM catalog.sources s JOIN catalog.recordings r ON r.id=s.recording_id
        UNION ALL SELECT 'identity','field',robot_id,id,NULL,NULL,NULL FROM catalog.fields WHERE column_name='f_' || id")?;
    // (kind, identity) -> (scope, stable key, preferred name).
    let mut bindings = HashMap::new();
    // (kind, scope, folded name) -> (identity, exact spelling).
    let mut aliases = HashMap::new();
    let mut reservations = HashSet::new();
    let mut identities = Vec::new();
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let row_kind: String = row.get(0)?;
        let kind: String = row.get(1)?;
        let scope: String = row.get(2)?;
        let entity: String = row.get(3)?;
        match row_kind.as_str() {
            "binding" => {
                let key: String = row.get(4)?;
                let preferred: String = row.get(5)?;
                let revision: i64 = row.get(6)?;
                if !["robot", "session", "source", "field"].contains(&kind.as_str())
                    || revision < 1
                    || bindings
                        .insert((kind, entity), (scope, key, preferred))
                        .is_some()
                {
                    return Err(invalid());
                }
            }
            "alias" => {
                let name: String = row.get(4)?;
                let folded: String = row.get(5)?;
                if name.to_ascii_lowercase() != folded
                    || aliases
                        .insert((kind, scope, folded), (entity, name))
                        .is_some()
                {
                    return Err(invalid());
                }
            }
            "reservation" => {
                let folded: Option<String> = row.get(5)?;
                if !reservations.insert((scope, folded)) {
                    return Err(invalid());
                }
            }
            "identity" => identities.push((kind, scope, entity)),
            _ => unreachable!("row kind is a literal in the validation statement"),
        }
    }
    for ((kind, entity), (scope, key, preferred)) in &bindings {
        for name in [key, preferred] {
            if !aliases
                .get(&(kind.clone(), scope.clone(), name.to_ascii_lowercase()))
                .is_some_and(|(owner, spelling)| owner == entity && spelling == name)
            {
                return Err(invalid());
            }
        }
    }
    for ((kind, scope, _), (entity, _)) in &aliases {
        if !bindings
            .get(&(kind.clone(), entity.clone()))
            .is_some_and(|b| &b.0 == scope)
        {
            return Err(invalid());
        }
    }
    for (kind, scope, entity) in identities {
        if !bindings.get(&(kind, entity)).is_some_and(|b| b.0 == scope) {
            return Err(invalid());
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceDeclaration {
    pub id: String,
    pub source_id: String,
    pub session_id: String,
    pub entry_id: i64,
    pub lifecycle: i64,
    pub declared_type: String,
    pub metadata: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Binding {
    pub recorded_signal_id: Option<String>,
    pub declarations: Vec<SourceDeclaration>,
    pub kind: String,
    pub entity_id: String,
    pub scope: String,
    pub key: String,
    pub preferred: String,
    pub revision: i64,
    pub aliases: Vec<String>,
    pub label: String,
    pub robot_id: String,
    pub season: Option<i32>,
    pub team: Option<i32>,
    pub session_id: Option<String>,
    pub source_id: Option<String>,
    pub original_path: Option<String>,
    pub declared_type: Option<String>,
    pub logical_type: Option<String>,
    pub relation: Option<String>,
    pub raw_example: Option<String>,
    pub full_history_example: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Discovery {
    pub snapshot_id: String,
    pub robots: Vec<Binding>,
    pub sessions: Vec<Binding>,
    pub sources: Vec<Binding>,
    pub fields: Vec<Binding>,
    pub semantics: String,
    pub analytical: Vec<AnalyticalBinding>,
    pub analytical_relations: Vec<AnalyticalRelation>,
    pub analytical_semantics: String,
}
impl Discovery {
    fn declaration(&self, field_id: &str) -> Option<&SourceDeclaration> {
        self.fields
            .iter()
            .flat_map(|f| &f.declarations)
            .find(|d| d.id == field_id)
    }
    pub fn raw_sample_sql(&self, field_id: &str) -> Option<String> {
        let field = self
            .fields
            .iter()
            .find(|f| f.declarations.iter().any(|d| d.id == field_id))?;
        let decl = self.declaration(field_id)?;
        let session = self
            .sessions
            .iter()
            .find(|s| s.entity_id == decl.session_id)?;
        let source = self
            .sources
            .iter()
            .find(|s| s.entity_id == decl.source_id)?;
        let column = quote_identifier(&field.preferred);
        Some(format!(
            "SELECT source_time_us, {column} FROM {} WHERE session_key={} AND source_key={} AND {column} IS NOT NULL ORDER BY source_sequence LIMIT 1000",
            field.relation.as_deref()?,
            literal(&session.key),
            literal(&source.key)
        ))
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn comparison_for_field(
        &self,
        field_id: &str,
        binding: &AnalyticalBinding,
    ) -> Option<String> {
        if !binding.field_ids.iter().any(|id| id == field_id) {
            return None;
        }
        let decl = self.declaration(field_id)?;
        let selected = self
            .sessions
            .iter()
            .find(|s| s.entity_id == decl.session_id)?;
        let other = self
            .fields
            .iter()
            .flat_map(|f| &f.declarations)
            .filter(|f| binding.field_ids.contains(&f.id))
            .filter_map(|f| self.sessions.iter().find(|s| s.entity_id == f.session_id))
            .filter(|s| s.entity_id != selected.entity_id)
            .map(|s| s.key.as_str())
            .min();
        let mut keys = vec![selected.key.as_str()];
        keys.extend(other);
        keys.sort_unstable();
        Some(comparison_sql(
            &binding.relation,
            &binding.column,
            &binding.logical_type,
            &keys,
        ))
    }
    pub fn analytical_sample_sql(
        &self,
        field_id: &str,
        binding: &AnalyticalBinding,
    ) -> Option<String> {
        if !binding.field_ids.iter().any(|id| id == field_id) {
            return None;
        }
        let decl = self.declaration(field_id)?;
        let session = self
            .sessions
            .iter()
            .find(|s| s.entity_id == decl.session_id)?;
        let source = self
            .sources
            .iter()
            .find(|s| s.entity_id == decl.source_id)?;
        Some(format!(
            "SELECT robot_key, session_key, source_key, source_time_us, session_time_us, {} FROM {} WHERE session_key={} AND source_key={} ORDER BY source_time_us LIMIT 1000",
            quote_identifier(&binding.column),
            binding.relation,
            literal(&session.key),
            literal(&source.key)
        ))
    }
    /// Raw samples of a whole session, from this discovery snapshot, never from a label.
    /// Filled samples name chosen signals only, since each one adds work.
    pub fn session_sql(&self, session_id: &str) -> Option<String> {
        let session = self.sessions.iter().find(|s| s.entity_id == session_id)?;
        let robot = self
            .robots
            .iter()
            .find(|r| r.entity_id == session.robot_id)?;
        let mut columns = vec![
            "robot_key".to_owned(),
            "session_key".into(),
            "source_key".into(),
            "source_time_us".into(),
            "source_sequence".into(),
        ];
        columns.extend(
            self.fields
                .iter()
                .filter(|b| b.robot_id == robot.entity_id)
                .map(|b| quote_identifier(&b.preferred)),
        );
        Some(format!(
            "SELECT {} FROM observations.{} WHERE session_key={} ORDER BY source_key, source_sequence LIMIT 1000",
            columns.join(", "),
            quote_identifier(&robot.preferred),
            literal(&session.key)
        ))
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalyticalRelation {
    pub robot_id: String,
    pub robot_key: String,
    pub relation: String,
    pub aliases: Vec<String>,
    pub metadata_columns: Vec<(String, String)>,
}

/// Public projections are injective even when reserved prefixes are nested.
pub(crate) fn analytical_name(name: &str, mapped: bool) -> String {
    let folded = name.to_ascii_lowercase();
    if folded.starts_with("signal:")
        || folded.starts_with("field:")
        || (mapped && METADATA.contains(&folded.as_str()))
    {
        format!("{}:{name}", if mapped { "signal" } else { "field" })
    } else {
        name.to_owned()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalyticalBinding {
    pub robot_id: String,
    pub signal_id: Option<String>,
    pub field_ids: Vec<String>,
    pub column: String,
    pub aliases: Vec<String>,
    pub logical_type: String,
    pub origin_columns: Vec<String>,
    pub alias_origin_columns: std::collections::BTreeMap<String, Vec<String>>,
    pub declared_type: String,
    pub relation: String,
    pub session_example: String,
    pub comparison_example: String,
    pub rename_example: String,
}

fn comparison_sql(relation: &str, column: &str, logical_type: &str, sessions: &[&str]) -> String {
    let keys = sessions
        .iter()
        .map(|key| literal(key))
        .collect::<Vec<_>>()
        .join(",");
    let predicate = if keys.is_empty() {
        "false".into()
    } else {
        format!("session_key IN ({keys})")
    };
    let aggregate = if matches!(logical_type, "BIGINT" | "DOUBLE" | "FLOAT" | "INTEGER") {
        "avg"
    } else {
        "count"
    };
    let quoted = quote_identifier(column);
    format!(
        "SELECT robot_key, session_key, {aggregate}({quoted}) AS epoch_aggregate FROM {relation} WHERE {predicate} GROUP BY robot_key, session_key ORDER BY session_key LIMIT 1000"
    )
}

/// Used by both native registration and discovery; names always bind directly.
pub(crate) fn analytical_bindings(
    conn: &Connection,
    robot: &str,
    c: &Control,
) -> Result<Vec<AnalyticalBinding>> {
    let preferred: String = conn.query_row(
        "SELECT preferred FROM catalog.name_bindings WHERE kind='robot' AND entity_id=?",
        [robot],
        |r| r.get(0),
    )?;
    let relation = format!("signals.{}", quote_identifier(&preferred));
    let mut declarations: HashMap<String, Vec<String>> = HashMap::new();
    let mut field_sessions = HashMap::new();
    let mut rows = conn.prepare("SELECT f.column_name,f.id,b.stable_key FROM catalog.fields f JOIN catalog.sources src ON src.id=f.source_id JOIN catalog.recordings rec ON rec.id=src.recording_id JOIN catalog.name_bindings b ON b.kind='session' AND b.entity_id=rec.session_id AND b.scope=f.robot_id WHERE f.robot_id=? ORDER BY f.source_id,f.lifecycle")?;
    for row in rows.query_map([robot], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (column, id, session) = row?;
        declarations.entry(column).or_default().push(id.clone());
        field_sessions.insert(id, session);
    }
    let mut aliases: HashMap<String, Vec<String>> = HashMap::new();
    for row in conn.prepare("SELECT entity_id,name FROM catalog.name_aliases WHERE kind='field' AND scope=? ORDER BY entity_id,name")?.query_map([robot],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))? {
        let (id,name)=row?;
        aliases.entry(id).or_default().push(name);
    }
    let mut result = Vec::new();
    let mut add = |signal_id: Option<String>,
                   field_ids: Vec<String>,
                   names: Vec<String>,
                   declared: String| {
        let mut sessions = field_ids
            .iter()
            .filter_map(|field| field_sessions.get(field))
            .collect::<Vec<_>>();
        sessions.sort_unstable();
        sessions.dedup();
        let mapped = signal_id.is_some();
        let names: Vec<_> = names.iter().map(|n| analytical_name(n, mapped)).collect();
        let column = names[0].clone();
        let quoted = quote_identifier(&column);
        let session_predicate = sessions
            .first()
            .map(|s| format!("session_key={}", literal(s)))
            .unwrap_or_else(|| "false".into());
        let all_keys = sessions
            .iter()
            .map(|s| literal(s))
            .collect::<Vec<_>>()
            .join(",");
        let rename_predicate = if all_keys.is_empty() {
            "false".into()
        } else {
            format!("session_key IN ({all_keys})")
        };
        let logical_type = import::sql_type(&declared).to_owned();
        let comparison_example = comparison_sql(
            &relation,
            &column,
            &logical_type,
            &sessions
                .iter()
                .take(2)
                .map(|s| s.as_str())
                .collect::<Vec<_>>(),
        );
        result.push(AnalyticalBinding {
            robot_id: robot.to_owned(), signal_id, field_ids, column: column.clone(),
            alias_origin_columns: names.iter().skip(1).map(|n|(n.clone(),vec![format!("{n}{ORIGIN_TIME}")])).collect(),
            aliases: names.into_iter().skip(1).collect(), logical_type, declared_type: declared,
            origin_columns: vec![format!("{column}{ORIGIN_TIME}")],
            relation: relation.clone(),
            session_example: format!("SELECT robot_key, session_key, source_key, source_time_us, session_time_us, {quoted} FROM {relation} WHERE {session_predicate} ORDER BY source_key, source_time_us LIMIT 1000"),
            rename_example: format!("SELECT robot_key, session_key, source_key, source_time_us, session_time_us, {quoted} FROM {relation} WHERE {rename_predicate} ORDER BY session_key, source_key, source_time_us LIMIT 1000"),
            comparison_example,
        });
    };
    for row in conn.prepare("SELECT f.id,f.column_name,f.declared_type,b.preferred FROM catalog.fields f JOIN catalog.raw_columns o ON o.field_id=f.id AND o.robot_id=f.robot_id JOIN catalog.name_bindings b ON b.kind='field' AND b.entity_id=f.id WHERE f.robot_id=? ORDER BY o.ordinal")?.query_map([robot],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?)))? {
        c.check()?;
        let (id, source_column, declared, preferred) = row?;
        let mut names = vec![preferred.clone()];
        names.extend(aliases.remove(&id).unwrap_or_default().into_iter().filter(|s| *s!=preferred));
        add(None,declarations.get(&source_column).cloned().unwrap_or_default(),names,declared);
    }
    for signal in super::mappings::read_signals(conn, Some(robot))? {
        c.check()?;
        let declared = conn.query_row(
            "SELECT declared_type FROM catalog.fields WHERE id=?",
            [&signal.field_ids[0]],
            |r| r.get(0),
        )?;
        let names = std::iter::once(signal.name.clone())
            .chain(signal.aliases)
            .collect();
        add(
            Some(signal.id),
            signal
                .field_ids
                .iter()
                .flat_map(|id| {
                    declarations
                        .get(&format!("f_{id}"))
                        .into_iter()
                        .flatten()
                        .cloned()
                })
                .collect(),
            names,
            declared,
        );
    }
    Ok(result)
}

impl Library {
    pub fn set_query_name(
        &self,
        kind: &str,
        entity: &str,
        expected_revision: i64,
        name: &str,
        c: &Control,
    ) -> Result<()> {
        self.set_query_name_as(
            kind,
            entity,
            expected_revision,
            name,
            &sync::Origin::local(),
            c,
        )
    }
    pub(crate) fn set_query_name_as(
        &self,
        kind: &str,
        entity: &str,
        expected_revision: i64,
        name: &str,
        origin: &sync::Origin,
        c: &Control,
    ) -> Result<()> {
        let submitted = entity;
        if !["robot", "field"].contains(&kind)
            || name.is_empty()
            || name.trim() != name
            || name.chars().count() > 256
            || name.chars().any(char::is_control)
        {
            return Err(Error::new(
                "invalid_name",
                "Choose robot or field and a name of 1–256 characters without surrounding spaces or control characters",
            ));
        }
        let _life = self.lifecycle(c)?;
        let _writer = self.writer(c)?;
        let conn = self.connect(false, c)?;
        let _interrupt = InterruptGuard::start(&conn, c)?;
        conn.execute_batch("BEGIN")?;
        let canonical;
        let entity = if kind == "field" {
            canonical = conn
                .query_row(
                    "SELECT substr(column_name,3) FROM catalog.fields WHERE id=?",
                    [entity],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .ok_or_else(|| Error::new("missing_entity", "Field no longer exists"))?;
            canonical.as_str()
        } else {
            entity
        };
        let table = if kind == "robot" { "robots" } else { "fields" };
        let found: i64 = conn.query_row(
            &format!("SELECT count(*) FROM catalog.{table} WHERE id=?"),
            [entity],
            |r| r.get(0),
        )?;
        if found != 1 {
            return Err(Error::new(
                "missing_entity",
                "Name target no longer exists; refresh discovery",
            ));
        }
        let (scope, revision): (String, i64) = conn.query_row(
            "SELECT scope,revision FROM catalog.name_bindings WHERE kind=? AND entity_id=?",
            params![kind, entity],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if revision != expected_revision {
            return Err(Error::new(
                "stale_revision",
                "Name changed; refresh discovery and retry",
            ));
        }
        let folded = name.to_ascii_lowercase();
        let own:i64=conn.query_row("SELECT count(*) FROM catalog.name_aliases WHERE kind=? AND scope=? AND entity_id=? AND folded=?",params![kind,scope,entity,folded],|r|r.get(0))?;
        let used: i64 = conn.query_row(
            "SELECT count(*) FROM catalog.name_aliases WHERE kind=? AND scope=? AND folded=?",
            params![kind, scope, folded],
            |r| r.get(0),
        )?;
        let reserved = if kind == "field" {
            column_reservations(&conn, &scope, None)?
        } else {
            HashSet::new()
        };
        if own == 0
            && (used > 0
                || SUFFIXES
                    .iter()
                    .any(|suffix| reserved.contains(&format!("{folded}{suffix}"))))
        {
            return Err(Error::new(
                "ambiguous_name",
                "This name is reserved; choose a different name",
            ));
        }
        if own == 0 {
            conn.execute(
                "INSERT INTO catalog.name_aliases VALUES (?,?,?,?,?)",
                params![kind, scope, entity, name, folded],
            )?;
        }
        // Case-only edits retain the previously published spelling in the aliases list.
        let preferred:String=conn.query_row("SELECT name FROM catalog.name_aliases WHERE kind=? AND scope=? AND entity_id=? AND folded=?",params![kind,scope,entity,folded],|r|r.get(0))?;
        conn.execute("UPDATE catalog.name_bindings SET preferred=?,revision=revision+1 WHERE kind=? AND entity_id=?",params![preferred,kind,entity])?;
        conn.execute_batch("UPDATE catalog.library SET modified_sequence=modified_sequence+1")?;
        super::publication::publish(&conn, if kind == "robot" { entity } else { &scope }, c)?;
        sync::record(
            &conn,
            origin,
            &sync::Operation::SetQueryName {
                name_kind: kind.into(),
                entity_id: submitted.into(),
                expected_revision,
                name: name.into(),
            },
        )?;
        c.check()?;
        conn.execute_batch("COMMIT")?;
        Ok(())
    }
    pub fn readable_names(&self, robot: Option<&str>, c: &Control) -> Result<Discovery> {
        self.snapshot(c)?.readable_names(robot, c)
    }
}
impl query::Snapshot {
    pub fn readable_names(&self, robot: Option<&str>, c: &Control) -> Result<Discovery> {
        let interrupt = InterruptGuard::start(&self.conn, c)?;
        let result = (|| {
            let conn = &self.conn;
            c.check()?;
            validate(conn)?;
            c.check()?;
            let mut result=Discovery{snapshot_id:self.snapshot_id.clone(),robots:vec![],sessions:vec![],sources:vec![],fields:vec![],analytical:vec![],analytical_relations:vec![],analytical_semantics:"One row per source timestamp. Each named signal is filled forward in time within its session and source, and <name>_origin_time_us is the source time it was logged. Filtering after filling keeps carried values. Averages are per epoch, not per recorded value or per second. Each named signal adds work, so name only the signals you need. Times are microseconds; session_time_us is null when alignment is unknown.".into(),semantics:"Raw observations grouped by recorded signal and SQL type. Times are source microseconds. Sparse fields are null. Equal-time events retain source_sequence; sources have independent clocks.".into()};
            let title = SESSION_TITLE_SQL;
            let practice = practice_join("lake.");
            let sql = format!(
                "SELECT b.kind,b.entity_id,b.scope,b.stable_key,b.preferred,b.revision,CASE b.kind WHEN 'robot' THEN rb.name WHEN 'session' THEN {title} WHEN 'source' THEN src.original_path ELSE f.name END,coalesce(rb.id,s.robot_id,src.robot_id,f.robot_id),CASE b.kind WHEN 'session' THEN s.id WHEN 'source' THEN rec.session_id WHEN 'field' THEN frec.session_id END,CASE b.kind WHEN 'source' THEN src.id WHEN 'field' THEN f.source_id END,f.name,f.declared_type,sc.signal_id FROM catalog.name_bindings b LEFT JOIN catalog.robots rb ON b.kind='robot' AND rb.id=b.entity_id LEFT JOIN catalog.sessions s ON b.kind='session' AND s.id=b.entity_id{practice} LEFT JOIN catalog.sources src ON b.kind='source' AND src.id=b.entity_id LEFT JOIN catalog.recordings rec ON rec.id=src.recording_id LEFT JOIN catalog.fields f ON b.kind='field' AND f.id=b.entity_id LEFT JOIN catalog.sources fsrc ON fsrc.id=f.source_id LEFT JOIN catalog.recordings frec ON frec.id=fsrc.recording_id LEFT JOIN catalog.signal_columns sc ON sc.field_id=f.id LEFT JOIN catalog.raw_columns ord ON ord.field_id=f.id WHERE coalesce(rb.id,s.robot_id,src.robot_id,f.robot_id) IS NOT NULL ORDER BY b.kind,b.scope,ord.ordinal,b.stable_key"
            );
            c.check()?;
            let bindings = conn
                .prepare(&sql)?
                .query_map([], |r| {
                    Ok(Binding {
                        recorded_signal_id: r.get(12)?,
                        declarations: Vec::new(),
                        kind: r.get(0)?,
                        entity_id: r.get(1)?,
                        scope: r.get(2)?,
                        key: r.get(3)?,
                        preferred: r.get(4)?,
                        revision: r.get(5)?,
                        label: r.get(6)?,
                        robot_id: r.get(7)?,
                        season: None,
                        team: None,
                        session_id: r.get(8)?,
                        source_id: r.get(9)?,
                        original_path: r.get(10)?,
                        declared_type: r.get(11)?,
                        logical_type: None,
                        relation: None,
                        aliases: vec![],
                        raw_example: None,
                        full_history_example: None,
                    })
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            c.check()?;
            let robot_context: HashMap<String, (i32, Option<i32>)> = conn
                .prepare("SELECT id,season,team FROM catalog.robots")?
                .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
                .collect::<std::result::Result<_, _>>()?;
            for mut binding in bindings {
                c.check()?;
                if robot.is_some_and(|r| r != binding.robot_id) {
                    continue;
                }
                if let Some((season, team)) = robot_context.get(&binding.robot_id) {
                    binding.season = Some(*season);
                    binding.team = *team;
                }
                if binding.kind == "robot" {
                    binding.relation = Some(format!(
                        "observations.{}",
                        quote_identifier(&binding.preferred)
                    ));
                }
                binding.aliases=conn.prepare("SELECT name FROM catalog.name_aliases WHERE kind=? AND entity_id=? ORDER BY name")?.query_map(params![binding.kind,binding.entity_id],|r|r.get(0))?.collect::<std::result::Result<Vec<_>,_>>()?;
                match binding.kind.as_str() {
                    "robot" => result.robots.push(binding),
                    "session" => result.sessions.push(binding),
                    "source" => result.sources.push(binding),
                    _ => result.fields.push(binding),
                }
            }
            if robot.is_some() && result.robots.is_empty() {
                return Err(Error::new(
                    "missing_entity",
                    "Robot no longer exists; refresh discovery",
                ));
            }
            let mut declarations: HashMap<String, Vec<SourceDeclaration>> = HashMap::new();
            let mut query = conn.prepare("SELECT substr(f.column_name,3),f.id,f.source_id,rec.session_id,f.entry_id,f.lifecycle,f.declared_type,f.metadata FROM catalog.fields f JOIN catalog.sources src ON src.id=f.source_id JOIN catalog.recordings rec ON rec.id=src.recording_id WHERE (? IS NULL OR f.robot_id=?) ORDER BY src.modified_sequence, f.lifecycle")?;
            for row in query.query_map(params![robot, robot], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    SourceDeclaration {
                        id: r.get(1)?,
                        source_id: r.get(2)?,
                        session_id: r.get(3)?,
                        entry_id: r.get(4)?,
                        lifecycle: r.get(5)?,
                        declared_type: r.get(6)?,
                        metadata: r.get(7)?,
                    },
                ))
            })? {
                let (column, decl) = row?;
                declarations.entry(column).or_default().push(decl);
            }
            for field in &mut result.fields {
                field.declarations = declarations.remove(&field.entity_id).unwrap_or_default();
                c.check()?;
                let rb = result
                    .robots
                    .iter()
                    .find(|r| r.entity_id == field.robot_id)
                    .ok_or_else(|| Error::new("invalid_names", "Missing robot binding"))?;
                let session = result
                    .sessions
                    .iter()
                    .find(|s| Some(&s.entity_id) == field.session_id.as_ref())
                    .ok_or_else(|| Error::new("invalid_names", "Missing session binding"))?;
                let source = result
                    .sources
                    .iter()
                    .find(|s| Some(&s.entity_id) == field.source_id.as_ref())
                    .ok_or_else(|| Error::new("invalid_names", "Missing source binding"))?;
                field.logical_type = field
                    .declared_type
                    .as_deref()
                    .map(import::sql_type)
                    .map(str::to_owned);
                field.relation = Some(format!("observations.{}", quote_identifier(&rb.preferred)));
                c.check()?;
                let prefix = format!(
                    "SELECT source_time_us, {} FROM observations.{} WHERE session_key={} AND source_key={}",
                    quote_identifier(&field.preferred),
                    quote_identifier(&rb.preferred),
                    literal(&session.key),
                    literal(&source.key)
                );
                field.raw_example = Some(format!(
                    "{prefix} AND {} IS NOT NULL ORDER BY source_sequence LIMIT 1000",
                    quote_identifier(&field.preferred)
                ));
                field.full_history_example =
                    Some(format!("{prefix} ORDER BY source_sequence LIMIT 1000"));
            }
            for rb in &result.robots {
                result.analytical_relations.push(AnalyticalRelation {
                    robot_id: rb.entity_id.clone(),
                    robot_key: rb.key.clone(),
                    relation: format!("signals.{}", quote_identifier(&rb.preferred)),
                    aliases: rb
                        .aliases
                        .iter()
                        .map(|a| format!("signals.{}", quote_identifier(a)))
                        .collect(),
                    metadata_columns: METADATA
                        .iter()
                        .filter(|n| **n != "source_sequence")
                        .map(|n| {
                            (
                                n.to_string(),
                                if matches!(*n, "source_time_us" | "session_time_us") {
                                    "BIGINT"
                                } else {
                                    "VARCHAR"
                                }
                                .to_owned(),
                            )
                        })
                        .collect(),
                });
                result
                    .analytical
                    .extend(analytical_bindings(conn, &rb.entity_id, c)?);
            }
            Ok(result)
        })();
        drop(interrupt);
        c.check().and(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn readable_discovery_rejects_cancelled_and_expired_controls() {
        let directory = tempfile::tempdir().unwrap();
        let library = Library::open(directory.path()).unwrap();
        let control = Control::new(Duration::from_secs(30));
        let robot = library
            .create_robot("Discovery", 2026, None, &control)
            .unwrap();
        let snapshot = library.snapshot(&control).unwrap();
        let expected =
            serde_json::to_value(snapshot.readable_names(Some(&robot), &control).unwrap()).unwrap();
        let cancelled = Control::new(Duration::from_secs(30));
        cancelled.cancel();
        assert_eq!(
            snapshot
                .readable_names(Some(&robot), &cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
        let expired = Control::new(Duration::ZERO);
        assert_eq!(
            snapshot
                .readable_names(Some(&robot), &expired)
                .unwrap_err()
                .code,
            "timeout"
        );
        assert_eq!(
            serde_json::to_value(snapshot.readable_names(Some(&robot), &control).unwrap()).unwrap(),
            expected
        );
    }

    #[test]
    fn readable_discovery_interrupts_sql_on_cancellation_and_deadline() {
        let directory = tempfile::tempdir().unwrap();
        let library = Library::open(directory.path()).unwrap();
        let control = Control::new(Duration::from_secs(30));
        let robot = library
            .create_robot("Interrupt discovery", 2026, None, &control)
            .unwrap();
        let expected =
            serde_json::to_value(library.readable_names(Some(&robot), &control).unwrap()).unwrap();
        for cancel in [true, false] {
            let snapshot = library.snapshot(&control).unwrap();
            // Shadow only the first discovery query with expensive read-only SQL.
            // No large fixture or telemetry materialization is needed.
            snapshot.conn.execute_batch("CREATE SCHEMA memory.catalog; CREATE VIEW memory.catalog.name_bindings AS SELECT 'robot' AS kind, '' AS scope, CAST(sum(i) AS VARCHAR) AS entity_id, 'robot' AS stable_key, 'robot' AS preferred, 1::BIGINT AS revision FROM range(10000000000) t(i); SET search_path='memory.catalog'").unwrap();
            // The validation UNION must bind completely before its expensive
            // name_bindings scan can execute and be interrupted.
            for table in [
                "name_aliases",
                "signal_name_reservations",
                "robots",
                "sessions",
                "sources",
                "recordings",
                "fields",
            ] {
                snapshot
                    .conn
                    .execute_batch(&format!(
                        "CREATE VIEW memory.catalog.{table} AS SELECT * FROM lake.catalog.{table}"
                    ))
                    .unwrap();
            }
            let operation = Control::new(if cancel {
                Duration::from_secs(5)
            } else {
                Duration::from_millis(50)
            });
            let fallback = snapshot.conn.interrupt_handle();
            let (done, receiver) = std::sync::mpsc::channel();
            let started = Instant::now();
            std::thread::scope(|scope| {
                // Bound the regression test itself if the operation guard is absent.
                scope.spawn(move || {
                    if receiver.recv_timeout(Duration::from_secs(2)).is_err() {
                        fallback.interrupt();
                    }
                });
                if cancel {
                    let operation = operation.clone();
                    scope.spawn(move || {
                        std::thread::sleep(Duration::from_millis(50));
                        operation.cancel();
                    });
                }
                let result = snapshot.readable_names(Some(&robot), &operation);
                done.send(()).unwrap();
                let error = result.unwrap_err();
                assert_eq!(
                    error.code,
                    if cancel { "cancelled" } else { "timeout" },
                    "{error:?}"
                );
                assert!(
                    started.elapsed() < Duration::from_secs(1),
                    "discovery must interrupt SQL before the test fallback"
                );
            });
            drop(snapshot);
            assert_eq!(
                serde_json::to_value(library.readable_names(Some(&robot), &control).unwrap())
                    .unwrap(),
                expected
            );
        }
    }

    #[test]
    fn registry_validation_preserves_relationship_and_reservation_checks() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE SCHEMA catalog; CREATE TABLE catalog.library(schema_version INTEGER); INSERT INTO catalog.library VALUES(13);
            CREATE TABLE catalog.robots(id VARCHAR); CREATE TABLE catalog.sessions(id VARCHAR,robot_id VARCHAR);
            CREATE TABLE catalog.recordings(id VARCHAR,session_id VARCHAR); CREATE TABLE catalog.sources(id VARCHAR,recording_id VARCHAR);
            CREATE TABLE catalog.fields(id VARCHAR,robot_id VARCHAR,column_name VARCHAR);
            INSERT INTO catalog.robots VALUES('r'); INSERT INTO catalog.sessions VALUES('session','r');
            INSERT INTO catalog.recordings VALUES('recording','session'); INSERT INTO catalog.sources VALUES('source','recording');
            INSERT INTO catalog.fields VALUES('field','r','f_field');").unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        for (kind, scope, entity, key) in [
            ("robot", "", "r", "robot"),
            ("session", "r", "session", "session"),
            ("source", "session", "source", "source"),
            ("field", "r", "field", "field"),
            ("robot", "", "retired", "retired"),
        ] {
            conn.execute(
                "INSERT INTO catalog.name_bindings VALUES(?,?,?,?,?,1)",
                params![kind, scope, entity, key, key],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO catalog.name_aliases VALUES(?,?,?,?,?)",
                params![kind, scope, entity, key, key],
            )
            .unwrap();
        }
        conn.execute_batch("INSERT INTO catalog.name_aliases VALUES('robot','','r','preferred','preferred'); UPDATE catalog.name_bindings SET preferred='preferred' WHERE entity_id='r'; INSERT INTO catalog.signal_name_reservations VALUES('r','removed-signal','speed','speed')").unwrap();
        validate(&conn).unwrap();
        for mutation in [
            "INSERT INTO catalog.name_bindings SELECT * FROM catalog.name_bindings WHERE entity_id='r'",
            "INSERT INTO catalog.name_aliases SELECT * FROM catalog.name_aliases WHERE entity_id='r'",
            "UPDATE catalog.name_bindings SET kind='unknown' WHERE entity_id='r'",
            "UPDATE catalog.name_bindings SET revision=0 WHERE entity_id='r'",
            "DELETE FROM catalog.name_aliases WHERE name='robot'",
            "DELETE FROM catalog.name_aliases WHERE name='preferred'",
            "INSERT INTO catalog.name_aliases VALUES('robot','','missing','orphan','orphan')",
            "UPDATE catalog.name_aliases SET scope='wrong' WHERE entity_id='r'",
            "DELETE FROM catalog.name_bindings WHERE entity_id='r'",
            "UPDATE catalog.sessions SET robot_id='wrong'",
            "UPDATE catalog.recordings SET session_id='wrong'",
            "UPDATE catalog.fields SET robot_id='wrong'",
            "INSERT INTO catalog.signal_name_reservations SELECT * FROM catalog.signal_name_reservations",
            "UPDATE catalog.name_aliases SET folded='WRONG' WHERE name='robot'",
        ] {
            conn.execute_batch("BEGIN").unwrap();
            conn.execute_batch(mutation).unwrap();
            assert_eq!(
                validate(&conn).unwrap_err().code,
                "invalid_names",
                "{mutation}"
            );
            conn.execute_batch("ROLLBACK").unwrap();
        }
        // Removed identities keep their reservations without making the library invalid.
        validate(&conn).unwrap();
    }

    #[test]
    fn normalization_and_display_titles_are_explicit() {
        for (input, kind, expected) in [
            ("  /Drive/Speed  ", "field", "/Drive/Speed"),
            ("机器人", "robot", "机器人"),
            ("123 Test", "session", "123 Test"),
            ("SELECT", "field", "SELECT"),
            ("a\"b';--c", "field", "a\"b';--c"),
            ("tab\there", "field", "tabhere"),
            (" \n ", "source", "source"),
        ] {
            assert_eq!(normalize(input, kind), expected);
        }
        assert_eq!(quote_identifier("a\"b"), "\"a\"\"b\"");
        assert_eq!(
            session_title("match", "2", "48", "ignored", false),
            "Qualification 48"
        );
        assert_eq!(
            session_title("match", "3", "2", "ignored", false),
            "Elimination 2"
        );
        assert_eq!(
            session_title("match", "0", "4", "ignored", false),
            "Match 4"
        );
        assert_eq!(
            session_title("practice", "", "", "test.wpilog", false),
            "test"
        );
        assert_eq!(
            session_title("practice", "", "", "test.wpilog", true),
            "test.wpilog"
        );
    }
}
