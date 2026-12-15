//! Transactional publication of the observations, epochs and signals views.
use super::*;
use duckdb::{Connection, params};

/// Version of the published SQL relations. Readers check it with the metadata version.
pub(crate) const CONTRACT_VERSION: i64 = 4;
/// Version of the SQL generator that wrote the relations.
pub(crate) const GENERATOR_VERSION: i64 = 4;

pub(crate) fn initialize(conn: &Connection) -> Result<()> {
    initialize_schema(conn)?;
    rebuild_discovery(conn)
}

pub(crate) fn initialize_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch("CREATE SCHEMA IF NOT EXISTS epochs; CREATE SCHEMA IF NOT EXISTS signals; CREATE SCHEMA IF NOT EXISTS raw; CREATE SCHEMA IF NOT EXISTS observations; CREATE SCHEMA IF NOT EXISTS discovery;
        CREATE TABLE catalog.discovery_publication(stored_hash VARCHAR);
        CREATE TABLE catalog.raw_publications(robot_id VARCHAR, contract_version INTEGER, generator_version INTEGER, definition_hash VARCHAR, stored_hash VARCHAR, relation_hashes VARCHAR, schema_revision BIGINT);
        CREATE TABLE catalog.published_columns(robot_id VARCHAR, relation_name VARCHAR, column_name VARCHAR, column_type VARCHAR, ordinal BIGINT);")?;
    Ok(())
}

pub(crate) fn rebuild_discovery(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!("DELETE FROM catalog.discovery_publication;
        CREATE OR REPLACE VIEW discovery.contract AS SELECT {CONTRACT_VERSION} AS contract_version,{GENERATOR_VERSION} AS generator_version,{} AS metadata_version,'development-only' AS support_status,'microseconds' AS time_unit,'Observations are sparse raw rows. Epochs have one row per source timestamp; the last value logged at that time wins and null means not logged. Signals fill each value forward in time within its session and source, and <name>_origin_time_us is the source time it was logged. Averages are per epoch.' AS semantics;
        CREATE OR REPLACE VIEW discovery.identities AS SELECT b.kind,b.scope,b.entity_id,b.stable_key,b.preferred,a.name AS alias FROM catalog.name_bindings b JOIN catalog.name_aliases a ON a.kind=b.kind AND a.scope=b.scope AND a.entity_id=b.entity_id;
        CREATE OR REPLACE VIEW discovery.columns AS SELECT p.*,r.name AS robot_name,b.stable_key AS robot_key,c.signal_id,f.id AS field_id,f.name AS field_name,f.source_id,f.declared_type,f.metadata FROM catalog.published_columns p JOIN catalog.robots r ON r.id=p.robot_id JOIN catalog.name_bindings b ON b.kind='robot' AND b.entity_id=r.id LEFT JOIN catalog.name_aliases a ON a.kind='field' AND a.scope=p.robot_id AND a.name=p.column_name LEFT JOIN catalog.fields f ON f.id=a.entity_id LEFT JOIN catalog.signal_columns c ON c.field_id=f.id;
        CREATE OR REPLACE VIEW discovery.signal_declarations AS SELECT c.signal_id,f.* FROM catalog.fields f JOIN catalog.signal_columns c ON f.column_name='f_' || c.field_id;
        CREATE OR REPLACE VIEW discovery.signal_fields AS SELECT s.robot_id,s.id AS signal_id,s.name AS signal_name,s.revision,a.name AS alias,f.field_id FROM catalog.signals s JOIN catalog.signal_fields f ON f.signal_id=s.id LEFT JOIN catalog.signal_aliases a ON a.signal_id=s.id;
        CREATE OR REPLACE VIEW discovery.publications AS SELECT * FROM catalog.raw_publications;", storage::SCHEMA_VERSION))?;
    let (title, practice) = (names::SESSION_TITLE_SQL, names::practice_join(""));
    conn.execute_batch(&format!("CREATE OR REPLACE VIEW discovery.sessions AS SELECT b.stable_key AS session_key,s.robot_id,s.id AS session_id,{title} AS session_name FROM catalog.sessions s{practice} JOIN catalog.name_bindings b ON b.kind='session' AND b.entity_id=s.id; CREATE OR REPLACE VIEW discovery.sources AS SELECT b.stable_key AS source_key,s.id,s.robot_id,s.recording_id,s.sha256,f.byte_length,f.retained_path,s.* EXCLUDE(id,robot_id,recording_id,sha256),p.format,p.bus,p.header_json,p.diagnostics_json FROM catalog.sources s JOIN catalog.files f USING(sha256) JOIN catalog.name_bindings b ON b.kind='source' AND b.entity_id=s.id LEFT JOIN catalog.source_provenance p ON p.source_id=s.id;"))?;
    conn.execute(
        "INSERT INTO catalog.discovery_publication VALUES (?)",
        [discovery_fingerprint(conn)?],
    )?;
    Ok(())
}

// Record native discovery SQL once at initialization, including empty libraries.
// Reads inspect these definitions without rebuilding any semantic SQL.
fn discovery_fingerprint(conn: &Connection) -> Result<String> {
    let definitions = conn.prepare("SELECT view_name,sql FROM duckdb_views() WHERE database_name='lake' AND schema_name='discovery' AND view_name IN ('contract','identities','columns','signal_fields','signal_declarations','publications','sessions','sources') ORDER BY view_name")?
        .query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?
        .collect::<std::result::Result<Vec<_>,_>>()?;
    if definitions.len() != 8 {
        return Err(Error::new(
            "publication_incompatible",
            "Discovery views are missing. Repair the publication with a compatible application.",
        ));
    }
    Ok(fingerprint(&definitions))
}

pub(crate) fn raw_sql(conn: &Connection, robot: &str, prefix: &str, c: &Control) -> Result<String> {
    storage::validate_robot_raw_columns(conn, robot)?;
    let mut columns = String::new();
    for row in conn.prepare("SELECT f.id,f.column_name,f.declared_type FROM catalog.fields f JOIN catalog.raw_columns o ON o.field_id=f.id AND o.robot_id=f.robot_id WHERE f.robot_id=? ORDER BY o.ordinal")?.query_map([robot], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))? {
        c.check()?;
        let (field, alias, declared) = row?;
        if field.len()!=32 || !field.bytes().all(|b|b.is_ascii_hexdigit()) || alias!=format!("f_{field}") {
            return Err(Error::new("invalid_catalog", "Invalid generated field identifier"));
        }
        columns.push_str(&format!(",CASE WHEN f.column_name={} THEN t.{} END AS {}", literal(&alias),storage::payload_column(&declared),names::quote_identifier(&alias)));
    }
    Ok(format!(
        "SELECT s.robot_id AS _hs_robot_id,r.session_id AS _hs_session_id,s.recording_id AS _hs_recording_id,t.source_id AS _hs_source_id,t.source_sequence AS _hs_source_sequence,t.source_time_us AS _hs_source_time_us{columns} FROM {prefix}telemetry.robot_{robot} t JOIN {prefix}catalog.fields f ON f.id=t.field_id JOIN {prefix}catalog.sources s ON s.id=t.source_id JOIN {prefix}catalog.recordings r ON r.id=s.recording_id"
    ))
}

pub(crate) fn readable_sql(
    conn: &Connection,
    robot: &str,
    prefix: &str,
    raw_prefix: &str,
    c: &Control,
) -> Result<String> {
    let (title, practice) = (names::SESSION_TITLE_SQL, names::practice_join(prefix));
    let mut columns = String::new();
    for row in conn.prepare("SELECT f.column_name,a.name FROM catalog.fields f JOIN catalog.raw_columns o ON o.field_id=f.id AND o.robot_id=f.robot_id JOIN catalog.name_aliases a ON a.kind='field' AND a.entity_id=f.id AND a.scope=f.robot_id WHERE f.robot_id=? ORDER BY o.ordinal,a.name")?.query_map([robot],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))? {
        c.check()?;
        let (column,name)=row?;
        columns.push_str(&format!(",raw.{} AS {}",names::quote_identifier(&column),names::quote_identifier(&name)));
    }
    Ok(format!(
        "SELECT rb.stable_key AS robot_key,r.name AS robot_name,sb.stable_key AS session_key,{title} AS session_name,src.stable_key AS source_key,raw._hs_source_time_us AS source_time_us,raw._hs_source_sequence AS source_sequence{columns} FROM {raw_prefix}raw.robot_{robot} raw JOIN {prefix}catalog.robots r ON r.id=raw._hs_robot_id JOIN {prefix}catalog.sessions s ON s.id=raw._hs_session_id{practice} JOIN {prefix}catalog.name_bindings rb ON rb.kind='robot' AND rb.entity_id=r.id AND rb.scope='' JOIN {prefix}catalog.name_bindings sb ON sb.kind='session' AND sb.entity_id=s.id AND sb.scope=r.id JOIN {prefix}catalog.name_bindings src ON src.kind='source' AND src.entity_id=raw._hs_source_id AND src.scope=s.id"
    ))
}

/// A published signal: its names and the typed columns whose values it takes.
struct Published {
    names: Vec<String>,
    declared: String,
    columns: Vec<String>,
}

fn published(conn: &Connection, robot: &str, c: &Control) -> Result<Vec<Published>> {
    storage::validate_robot_raw_columns(conn, robot)?;
    let mut output = Vec::<Published>::new();
    let mut typed = std::collections::HashMap::new();
    // Preferred name first, then the other aliases, in column order.
    let mut stmt = conn.prepare("SELECT f.id,f.column_name,f.declared_type,a.name FROM catalog.raw_columns o JOIN catalog.fields f ON f.id=o.field_id AND f.robot_id=o.robot_id JOIN catalog.name_bindings b ON b.kind='field' AND b.entity_id=f.id JOIN catalog.name_aliases a ON a.kind='field' AND a.entity_id=f.id AND a.scope=f.robot_id WHERE o.robot_id=? ORDER BY o.ordinal,(a.name=b.preferred) DESC,a.name")?;
    for row in stmt.query_map([robot], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })? {
        c.check()?;
        let (field, column, declared, name) = row?;
        if field.len() != 32
            || !field.bytes().all(|b| b.is_ascii_hexdigit())
            || column != format!("f_{field}")
        {
            return Err(Error::new(
                "invalid_catalog",
                "Invalid generated field identifier",
            ));
        }
        let name = names::analytical_name(&name, false);
        match output.last_mut().filter(|p| p.columns[0] == column) {
            Some(last) => last.names.push(name),
            None => {
                typed.insert(field, (column.clone(), declared.clone()));
                output.push(Published {
                    names: vec![name],
                    declared,
                    columns: vec![column],
                });
            }
        }
    }
    // A mapping joins typed columns into one signal; the latest value by source sequence wins.
    for signal in super::mappings::read_signals(conn, Some(robot))? {
        c.check()?;
        let mut columns = Vec::with_capacity(signal.field_ids.len());
        let mut declared = None;
        for field in &signal.field_ids {
            let (column, kind) = typed.get(field).ok_or_else(|| {
                Error::new(
                    "invalid_catalog",
                    "A mapped signal refers to a missing typed column",
                )
            })?;
            declared.get_or_insert_with(|| kind.clone());
            columns.push(column.clone());
        }
        columns.sort();
        columns.dedup();
        output.push(Published {
            names: std::iter::once(&signal.name)
                .chain(&signal.aliases)
                .map(|name| names::analytical_name(name, true))
                .collect(),
            declared: declared
                .ok_or_else(|| Error::new("invalid_catalog", "A mapped signal has no fields"))?,
            columns,
        });
    }
    Ok(output)
}

/// One row per session, source and source time. A signal is null where it was not logged.
/// Each source file has one continuous clock, so values logged late still land at their own time.
fn epochs_sql(signals: &[Published], robot: &str) -> String {
    let (mut pivot, mut projection) = (String::new(), String::new());
    for (index, signal) in signals.iter().enumerate() {
        let columns = signal
            .columns
            .iter()
            .map(|c| literal(c))
            .collect::<Vec<_>>()
            .join(",");
        // Grouping keeps every column, so each signal takes its own latest value.
        pivot.push_str(&format!(
            ",arg_max(t.{},CASE WHEN f.column_name IN ({columns}) THEN t.source_sequence END) AS _v{index}",
            storage::payload_column(&signal.declared)
        ));
        for name in &signal.names {
            projection.push_str(&format!(
                ",p._v{index} AS {}",
                names::quote_identifier(name)
            ));
        }
    }
    let (title, practice) = (names::SESSION_TITLE_SQL, names::practice_join(""));
    // Placement rows carry the keys, so a filter on either reaches the telemetry scan.
    format!(
        "WITH p AS (SELECT t.source_id,a.session_id,a.session_key,a.source_key,a.offset_us,t.source_time_us{pivot} FROM telemetry.robot_{robot} t JOIN catalog.fields f ON f.id=t.field_id JOIN catalog.alignments a ON a.source_id=t.source_id GROUP BY t.source_id,a.session_id,a.session_key,a.source_key,a.offset_us,t.source_time_us) SELECT rb.stable_key AS robot_key,r.name AS robot_name,p.session_key,{title} AS session_name,p.source_key,p.source_time_us,p.source_time_us+p.offset_us AS session_time_us{projection} FROM p JOIN catalog.sources so ON so.id=p.source_id JOIN catalog.sessions s ON s.id=p.session_id JOIN catalog.robots r ON r.id=so.robot_id JOIN catalog.name_bindings rb ON rb.kind='robot' AND rb.entity_id=r.id AND rb.scope=''{practice}"
    )
}

/// Each signal filled forward in time within its session and source, with the time it was logged.
fn signals_sql(signals: &[Published], epochs: &str) -> String {
    const WINDOW: &str = "OVER (PARTITION BY e.session_key,e.source_key ORDER BY e.source_time_us ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)";
    let mut projection = String::new();
    for name in signals.iter().flat_map(|s| &s.names) {
        let column = names::quote_identifier(name);
        let origin = names::quote_identifier(&format!("{name}{}", names::ORIGIN_TIME));
        projection.push_str(&format!(
            ",last_value(e.{column} IGNORE NULLS) {WINDOW} AS {column},last_value(CASE WHEN e.{column} IS NOT NULL THEN e.source_time_us END IGNORE NULLS) {WINDOW} AS {origin}"
        ));
    }
    format!(
        "SELECT e.robot_key,e.robot_name,e.session_key,e.session_name,e.source_key,e.source_time_us,e.session_time_us{projection} FROM {epochs} e"
    )
}

fn definitions(conn: &Connection, robot: &str, c: &Control) -> Result<Vec<(String, String)>> {
    let mut definitions = vec![(format!("raw.robot_{robot}"), raw_sql(conn, robot, "", c)?)];
    let readable = readable_sql(conn, robot, "", "", c)?;
    let signals = published(conn, robot, c)?;
    let epochs = epochs_sql(&signals, robot);
    for alias in conn.prepare("SELECT name FROM catalog.name_aliases WHERE kind='robot' AND entity_id=? ORDER BY name")?.query_map([robot],|r|r.get::<_,String>(0))? {
        let alias = names::quote_identifier(&alias?);
        definitions.push((format!("observations.{alias}"),readable.clone()));
        definitions.push((format!("epochs.{alias}"),epochs.clone()));
        definitions.push((format!("signals.{alias}"),signals_sql(&signals, &format!("epochs.{alias}"))));
    }
    Ok(definitions)
}

fn fingerprint(definitions: &[(String, String)]) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(definitions).expect("SQL strings serialize"))
    )
}

pub(crate) fn publish(conn: &Connection, robot: &str, c: &Control) -> Result<()> {
    publish_with_progress(conn, robot, c, |_, _| Ok(()))
}

pub(crate) fn publish_with_progress(
    conn: &Connection,
    robot: &str,
    c: &Control,
    mut progress: impl FnMut(u64, u64) -> Result<()>,
) -> Result<()> {
    progress(0, 0)?;
    write_views(conn, robot, c, false, &mut progress)
}

pub(crate) fn rebuild_robot(conn: &Connection, robot: &str, c: &Control) -> Result<()> {
    write_views(conn, robot, c, true, |_, _| Ok(()))
}

fn write_views(
    conn: &Connection,
    robot: &str,
    c: &Control,
    repair: bool,
    mut progress: impl FnMut(u64, u64) -> Result<()>,
) -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    require(conn)?;
    let previous: Option<(String, i64)> = conn
        .prepare(
            "SELECT relation_hashes,schema_revision FROM catalog.raw_publications WHERE robot_id=?",
        )?
        .query_map([robot], |r| Ok((r.get(0)?, r.get(1)?)))?
        .next()
        .transpose()?;
    let revision = previous.as_ref().map_or(1, |(_, n)| n + 1);
    let mut previous_hashes = BTreeMap::<String, String>::new();
    if let Some((hashes, _)) = previous.filter(|_| !repair) {
        validate_recorded(conn, robot, c)?;
        previous_hashes =
            serde_json::from_str(&hashes).map_err(|e| Error::new("publication_incompatible", e))?;
    }
    let started = Instant::now();
    let definitions = definitions(conn, robot, c)?;
    let hashes: BTreeMap<_, _> = definitions
        .iter()
        .map(|(relation, sql)| {
            (
                relation.clone(),
                format!("{:x}", Sha256::digest(sql.as_bytes())),
            )
        })
        .collect();
    let changed = |name: &String| hashes.get(name) != previous_hashes.get(name);
    if !definitions.iter().any(|(name, _)| changed(name)) {
        return Ok(());
    }
    // Observations select from the raw view and signals from epochs, so their
    // column types follow those even when their own SQL text is unchanged.
    let raw_changed = changed(&format!("raw.robot_{robot}"));
    let changes: Vec<_> = definitions
        .iter()
        .filter(|(name, _)| {
            changed(name)
                || (raw_changed && name.starts_with("observations."))
                || name
                    .strip_prefix("signals.")
                    .is_some_and(|alias| changed(&format!("epochs.{alias}")))
        })
        .collect();
    // Only replace definitions this publisher already owns. A new alias must
    // never silently take over a user-created relation.
    for (relation, _) in &definitions {
        let (schema, name) = relation.split_once('.').unwrap();
        let name = name
            .strip_prefix('"')
            .and_then(|n| n.strip_suffix('"'))
            .unwrap_or(name)
            .replace("\"\"", "\"");
        let exists:i64=conn.query_row("SELECT count(*) FROM information_schema.tables WHERE table_catalog='lake' AND table_schema=? AND translate(table_name,'ABCDEFGHIJKLMNOPQRSTUVWXYZ','abcdefghijklmnopqrstuvwxyz')=?",params![schema,name.to_ascii_lowercase()],|r|r.get(0))?;
        let owned: i64 = if schema == "raw" {
            conn.query_row(
                "SELECT count(*) FROM catalog.raw_publications WHERE robot_id=?",
                [robot],
                |r| r.get(0),
            )?
        } else {
            conn.query_row("SELECT count(*) FROM catalog.published_columns WHERE robot_id=? AND relation_name=?",params![robot,relation],|r|r.get(0))?
        };
        if exists > 0 && owned == 0 {
            return Err(Error::new(
                "publication_conflict",
                format!("Relation {relation} already exists. Choose a different query name."),
            ));
        }
    }
    let total = changes.len() as u64;
    progress(0, total)?;
    // Manifest rows for relations no longer published would still be fingerprinted.
    let current = definitions
        .iter()
        .map(|(relation, _)| literal(relation))
        .collect::<Vec<_>>()
        .join(",");
    conn.execute(
        &format!("DELETE FROM catalog.published_columns WHERE robot_id=? AND relation_name NOT IN ({current})"),
        [robot],
    )?;
    for (index, (relation, sql)) in changes.into_iter().enumerate() {
        c.check()?;
        conn.execute(
            "DELETE FROM catalog.published_columns WHERE robot_id=? AND relation_name=?",
            params![robot, relation],
        )?;
        if changed(relation) {
            conn.execute_batch(&format!("CREATE OR REPLACE VIEW {relation} AS {sql}"))?;
        }
        {
            let columns = conn
                .prepare(&format!("DESCRIBE SELECT * FROM lake.{relation}"))?
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let mut manifest =
                conn.appender_to_catalog_and_db("published_columns", "lake", "catalog")?;
            for (ordinal, (name, kind)) in columns.into_iter().enumerate() {
                manifest.append_row(params![robot, relation, name, kind, ordinal as i64])?;
            }
            manifest.flush()?;
        }
        progress(index as u64 + 1, total)?;
    }
    conn.execute(
        "DELETE FROM catalog.raw_publications WHERE robot_id=?",
        [robot],
    )?;
    let definition_hash = fingerprint(&definitions);
    let relation_hashes =
        serde_json::to_string(&hashes).map_err(|e| Error::new("serialization", e))?;
    let stored_hash = stored_fingerprint(
        conn,
        &definitions,
        &definition_hash,
        &relation_hashes,
        revision,
    )?;
    conn.execute(
        "INSERT INTO catalog.raw_publications VALUES (?,?,?,?,?,?,?)",
        params![
            robot,
            CONTRACT_VERSION,
            GENERATOR_VERSION,
            definition_hash,
            stored_hash,
            relation_hashes,
            revision
        ],
    )?;
    crate::diagnostics::log("DEBUG",serde_json::json!({"event":"raw_publication_generated","robot_id":robot,"definitions":total,"elapsed_seconds":started.elapsed().as_secs_f64()}).to_string());
    Ok(())
}

pub(crate) fn validate_robot(conn: &Connection, robot: &str, c: &Control) -> Result<()> {
    let definitions = definitions(conn, robot, c)?;
    let count:i64=conn.query_row("SELECT count(*) FROM catalog.raw_publications WHERE robot_id=? AND contract_version=? AND generator_version=? AND definition_hash=?",params![robot,CONTRACT_VERSION,GENERATOR_VERSION,fingerprint(&definitions)],|r|r.get(0))?;
    if count != 1 {
        return Err(Error::new(
            "publication_incompatible",
            "Published views are missing or stale. Open with a compatible application and repair the publication.",
        ));
    }
    validate_recorded(conn, robot, c)
}

pub(crate) fn validate_recorded(conn: &Connection, robot: &str, c: &Control) -> Result<()> {
    require(conn)?;
    c.check()?;
    let count: i64 = conn.query_row("SELECT count(*) FROM catalog.raw_publications WHERE robot_id=? AND contract_version=? AND generator_version=?", params![robot, CONTRACT_VERSION, GENERATOR_VERSION], |r| r.get(0))?;
    if count != 1 {
        return Err(Error::new(
            "publication_incompatible",
            "Analytical views are missing or incompatible. Repair the publication with a compatible application.",
        ));
    }
    let definitions = conn.prepare("SELECT DISTINCT relation_name FROM catalog.published_columns WHERE robot_id=? ORDER BY relation_name")?.query_map([robot], |r| Ok((r.get::<_,String>(0)?, String::new())))?.collect::<std::result::Result<Vec<_>,_>>()?;
    let (stored,definition_hash,relation_hashes,revision): (String,String,String,i64) = conn.query_row(
        "SELECT stored_hash,definition_hash,relation_hashes,schema_revision FROM catalog.raw_publications WHERE robot_id=?",
        [robot],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
    )?;
    if stored
        != stored_fingerprint(
            conn,
            &definitions,
            &definition_hash,
            &relation_hashes,
            revision,
        )
        .map_err(|_| {
            Error::new(
                "publication_incompatible",
                "Stored views are missing. Repair the publication with a compatible application.",
            )
        })?
    {
        return Err(Error::new(
            "publication_incompatible",
            "Published definitions changed. Repair the publication with a compatible application.",
        ));
    }
    // CREATE VIEW and DESCRIBE bind the complete graph during publication.
    // The stored fingerprint covers both native SQL and the resulting column
    // manifest. Rebinding each nested view here repeats the expensive analytical
    // planner work even for unrelated catalog queries, without adding evidence
    // when those recorded inputs are unchanged. The user's query binds normally.
    Ok(())
}

fn stored_fingerprint(
    conn: &Connection,
    definitions: &[(String, String)],
    definition_hash: &str,
    relation_hashes: &str,
    revision: i64,
) -> Result<String> {
    let mut stored = vec![
        ("schema_revision".into(), revision.to_string()),
        ("definition_hash".into(), definition_hash.to_owned()),
        ("relation_hashes".into(), relation_hashes.to_owned()),
    ];
    for (relation, _) in definitions {
        let (schema, name) = relation.split_once('.').unwrap();
        let name = name
            .strip_prefix('"')
            .and_then(|n| n.strip_suffix('"'))
            .unwrap_or(name)
            .replace("\"\"", "\"");
        let sql:String=conn.query_row("SELECT sql FROM duckdb_views() WHERE database_name='lake' AND schema_name=? AND view_name=?",params![schema,name],|r|r.get(0))?;
        stored.push((relation.clone(), sql));
        let columns = conn.prepare("SELECT column_name,column_type,ordinal FROM catalog.published_columns WHERE relation_name=? ORDER BY ordinal")?
            .query_map([relation], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?)))?
            .collect::<std::result::Result<Vec<_>,_>>()?;
        stored.push((
            format!("columns:{relation}"),
            serde_json::to_string(&columns).expect("Column metadata serializes"),
        ));
    }
    stored.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(fingerprint(&stored))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_discovery_damage_rejected(sql: &str) {
        for populated in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let library = Library::open(dir.path()).unwrap();
            let c = Control::default();
            library.initialize(&c).unwrap();
            if populated {
                library.create_robot("Robot", 2026, None, &c).unwrap();
            }
            let conn = library.connect(false, &c).unwrap();
            conn.execute_batch(sql).unwrap();
            let before: Vec<String> = conn.prepare("SELECT sql FROM duckdb_views() WHERE database_name='lake' AND schema_name='discovery' ORDER BY view_name").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<std::result::Result<_,_>>().unwrap();
            let query_error = library
                .query("SELECT 1", Default::default(), &c)
                .unwrap_err();
            assert_eq!(query_error.code, "publication_incompatible");
            assert!(query_error.message.contains("Repair"));
            assert_eq!(
                library.readable_names(None, &c).unwrap_err().code,
                "publication_incompatible"
            );
            let after: Vec<String> = conn.prepare("SELECT sql FROM duckdb_views() WHERE database_name='lake' AND schema_name='discovery' ORDER BY view_name").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<std::result::Result<_,_>>().unwrap();
            assert_eq!(before, after, "Reads must not implicitly repair discovery");
        }
    }

    #[test]
    fn dropped_discovery_view_fails_reads_and_discovery() {
        assert_discovery_damage_rejected("DROP VIEW discovery.signal_fields");
    }

    #[test]
    fn replaced_discovery_view_fails_reads_and_discovery() {
        assert_discovery_damage_rejected(
            "CREATE OR REPLACE VIEW discovery.signal_fields AS SELECT 'wrong' AS signal_name",
        );
    }

    #[test]
    fn changed_column_manifest_fails_without_rebinding_or_repair() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let c = Control::default();
        let robot = library.create_robot("Robot", 2026, None, &c).unwrap();
        let conn = library.connect(false, &c).unwrap();
        conn.execute_batch(
            "UPDATE catalog.published_columns SET column_type='BLOB' WHERE column_name='robot_key'",
        )
        .unwrap();
        assert_eq!(
            library
                .query("SELECT * FROM signals.robot", Default::default(), &c)
                .unwrap_err()
                .code,
            "publication_incompatible"
        );
        assert_eq!(
            library.readable_names(Some(&robot), &c).unwrap_err().code,
            "publication_incompatible"
        );
        assert_eq!(conn.query_row("SELECT column_type FROM catalog.published_columns WHERE relation_name='signals.\"Robot\"' AND column_name='robot_key'", [], |r| r.get::<_,String>(0)).unwrap(), "BLOB");
    }

    #[test]
    fn damaged_epochs_view_fails_reads_and_discovery_without_repair() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let c = Control::default();
        let robot = library.create_robot("Robot", 2026, None, &c).unwrap();
        let conn = library.connect(false, &c).unwrap();
        conn.execute_batch("DROP VIEW epochs.\"Robot\"").unwrap();
        assert_eq!(
            library
                .query("SELECT * FROM signals.robot", Default::default(), &c)
                .unwrap_err()
                .code,
            "publication_incompatible"
        );
        assert_eq!(
            library.readable_names(Some(&robot), &c).unwrap_err().code,
            "publication_incompatible"
        );
        assert_eq!(conn.query_row("SELECT count(*) FROM duckdb_views() WHERE database_name='lake' AND schema_name='epochs'", [], |r| r.get::<_,i64>(0)).unwrap(), 0);
    }

    #[test]
    fn differently_cased_unowned_view_rejects_alias_and_rolls_back() {
        let directory = tempfile::tempdir().unwrap();
        let library = Library::open(directory.path()).unwrap();
        let control = Control::default();
        let robot = library.create_robot("Robot", 2026, None, &control).unwrap();
        let conn = library.connect(false, &control).unwrap();
        conn.execute_batch("CREATE VIEW observations.\"REPORT\" AS SELECT 42 AS preserved")
            .unwrap();
        let sql = || {
            conn.query_row("SELECT sql FROM duckdb_views() WHERE database_name='lake' AND schema_name='observations' AND view_name='REPORT'", [], |r|r.get::<_,String>(0)).unwrap()
        };
        let before = sql();
        let sequence: i64 = conn
            .query_row("SELECT modified_sequence FROM catalog.library", [], |r| {
                r.get(0)
            })
            .unwrap();
        let error = library
            .set_query_name("robot", &robot, 1, "report", &control)
            .unwrap_err();
        assert_eq!(error.code, "publication_conflict");
        assert_eq!(sql(), before);
        assert_eq!(
            conn.query_row("SELECT preserved FROM observations.report", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            42
        );
        assert_eq!(conn.query_row("SELECT count(*) FROM catalog.name_aliases WHERE kind='robot' AND entity_id=? AND folded='report'", [&robot], |r|r.get::<_,i64>(0)).unwrap(), 0);
        assert_eq!(conn.query_row("SELECT preferred,revision FROM catalog.name_bindings WHERE kind='robot' AND entity_id=?", [&robot], |r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?))).unwrap(), ("Robot".to_owned(),1));
        assert_eq!(
            conn.query_row("SELECT modified_sequence FROM catalog.library", [], |r| r
                .get::<_, i64>(
                0
            ))
            .unwrap(),
            sequence
        );
        assert_eq!(
            conn.query_row("SELECT count(*) FROM observations.robot", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

pub(crate) fn require(conn: &Connection) -> Result<()> {
    let discovery_valid = (|| -> Result<bool> {
        let expected = conn
            .prepare("SELECT stored_hash FROM catalog.discovery_publication")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(expected.as_slice() == [discovery_fingerprint(conn)?])
    })();
    if !matches!(discovery_valid, Ok(true)) {
        return Err(Error::new(
            "publication_incompatible",
            "Discovery definitions are missing or changed. Repair the publication with a compatible application.",
        ));
    }
    let contract = conn.query_row("SELECT contract_version,generator_version,metadata_version FROM lake.discovery.contract", [], |r| Ok((r.get::<_,i32>(0)?, r.get::<_,i32>(1)?, r.get::<_,i32>(2)?))).map_err(|_| Error::new("publication_incompatible", "The SQL publication contract is missing. Repair it with a compatible application."))?;
    let metadata: i32 = conn.query_row("SELECT schema_version FROM catalog.library", [], |r| {
        r.get(0)
    })?;
    if contract != (CONTRACT_VERSION as i32, GENERATOR_VERSION as i32, metadata) {
        return Err(Error::new(
            "publication_incompatible",
            "The SQL publication contract is incompatible. Repair it with a compatible application.",
        ));
    }
    Ok(())
}
