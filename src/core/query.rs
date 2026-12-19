use super::*;
use base64::Engine;
use duckdb::{Connection, types::Value};
use serde_json::{Value as Json, json};
use std::sync::Mutex;
pub const MAX_SQL_BYTES: usize = 1024 * 1024;
#[derive(Debug, Clone, Copy, Serialize, serde::Deserialize, PartialEq)]
pub struct Limits {
    pub rows: usize,
    pub bytes: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            rows: 10000,
            bytes: 16 * 1024 * 1024,
        }
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct Column {
    pub name: String,
    pub logical_type: String,
    pub encoding: &'static str,
}
#[derive(Debug, Clone, Serialize)]
pub struct QueryResult {
    #[serde(skip_serializing)]
    pub history_save: Option<super::history::SaveStatus>,
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Json>>,
    pub complete: bool,
    pub snapshot_id: String,
    pub run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_reason: Option<Json>,
}

/// Closed capability list: no extension mutation helpers or dynamic SQL evaluators.
const FUNCTIONS: &str = "count sum avg min max first last any_value arg_min arg_max median quantile quantile_cont quantile_disc stddev stddev_pop stddev_samp variance var_pop var_samp corr covar_pop covar_samp bool_and bool_or bit_and bit_or string_agg list array_agg row_number rank dense_rank percent_rank cume_dist ntile lag lead first_value last_value nth_value abs sign round floor ceil ceiling trunc sqrt cbrt pow power exp ln log log10 sin cos tan asin acos atan atan2 pi degrees radians greatest least coalesce ifnull nullif if concat concat_ws lower upper length char_length octet_length substring substr left right trim ltrim rtrim replace starts_with ends_with contains split_part string_split regexp_matches regexp_replace regexp_extract list_value list_extract list_length array_length list_sum list_avg list_min list_max list_sort list_reverse list_distinct list_contains list_concat list_slice list_position list_append list_prepend array_to_string range generate_series unnest encode decode hex unhex to_base64 from_base64 typeof isfinite isinf isnan";
/// Names DuckDB's parser gives to operators and SQL syntax such as `LIKE`, `EXTRACT` and `INTERVAL`.
const SYNTAX: &str = "+ - * / // % ^ ** || & | << >> ~ @ ^@ ~~ !~~ ~~* !~~* ~~~ like_escape not_like_escape ilike_escape not_ilike_escape regexp_full_match count_star date_part overlay position row map struct_pack struct_extract to_years to_months to_days to_hours to_minutes to_seconds to_milliseconds to_microseconds to_weeks to_quarters";
const CLASSES: &str = "BETWEEN CASE CAST COLLATE COLUMN_REF COMPARISON CONJUNCTION CONSTANT FUNCTION OPERATOR STAR SUBQUERY TYPE WINDOW POSITIONAL_REFERENCE PARAMETER";
const NODES: &str = "SELECT_NODE SET_OPERATION_NODE RECURSIVE_CTE_NODE BASE_TABLE EMPTY JOIN SUBQUERY TABLE_FUNCTION EXPRESSION_LIST PIVOT
DISTINCT_MODIFIER LIMIT_MODIFIER LIMIT_PERCENT_MODIFIER ORDER_MODIFIER ORDER_DEFAULT ASCENDING DESCENDING
ARRAY_CONSTRUCTOR ARRAY_EXTRACT ARRAY_SLICE STRUCT_EXTRACT CASE_EXPR COLLATE COLUMN_REF FUNCTION STAR TYPE VALUE_CONSTANT VALUE_PARAMETER POSITIONAL_REFERENCE
COMPARE_BETWEEN COMPARE_NOT_BETWEEN COMPARE_EQUAL COMPARE_NOTEQUAL COMPARE_LESSTHAN COMPARE_GREATERTHAN COMPARE_LESSTHANOREQUALTO COMPARE_GREATERTHANOREQUALTO
COMPARE_IN COMPARE_NOT_IN COMPARE_DISTINCT_FROM COMPARE_NOT_DISTINCT_FROM CONJUNCTION_AND CONJUNCTION_OR
OPERATOR_CAST OPERATOR_COALESCE OPERATOR_NULLIF OPERATOR_IS_NULL OPERATOR_IS_NOT_NULL OPERATOR_NOT
WINDOW_AGGREGATE WINDOW_CUME_DIST WINDOW_FIRST_VALUE WINDOW_LAG WINDOW_LAST_VALUE WINDOW_LEAD WINDOW_NTH_VALUE WINDOW_NTILE WINDOW_PERCENT_RANK WINDOW_RANK WINDOW_RANK_DENSE WINDOW_ROW_NUMBER";
/// The parser's own memory limit. Larger trees fail with a normal error.
const PARSER_MEMORY: &str = "256MB";

fn violation(message: impl Into<String>) -> Error {
    Error::new("read_only_violation", message.into())
}

fn listed(list: &str, value: &str) -> bool {
    list.split_whitespace().any(|v| v == value)
}

/// One open object or array in the syntax tree.
#[derive(Default)]
struct Frame {
    object: bool,
    key: Option<String>,
    parent_key: String,
    strings: Vec<(String, String)>,
    has_at_clause: bool,
}
impl Frame {
    fn get(&self, name: &str) -> Option<&str> {
        self.strings
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Accepts one SELECT query made only of known syntax and allowlisted functions.
/// DuckDB parses it, so the check sees exactly what the engine would run.
pub fn validate(sql: &str) -> Result<()> {
    validate_functions(sql, "")
}

pub(super) fn validate_functions(sql: &str, extra: &str) -> Result<()> {
    static PARSER: Mutex<Option<Connection>> = Mutex::new(None);
    if sql.len() > MAX_SQL_BYTES {
        return Err(Error::new(
            "invalid_sql",
            "SQL exceeds the 1 MiB input limit",
        ));
    }
    if sql.contains('\0') {
        return Err(Error::new("invalid_sql", "SQL contains a NUL character"));
    }
    let tree: String = {
        let mut parser = PARSER.lock().unwrap_or_else(|p| p.into_inner());
        if parser.is_none() {
            let conn = Connection::open_in_memory()?;
            conn.execute_batch(&format!("SET autoinstall_known_extensions=false; SET autoload_known_extensions=false; SET threads=1; SET memory_limit='{PARSER_MEMORY}'; SET enable_external_access=false; SET lock_configuration=true"))?;
            *parser = Some(conn);
        }
        parser
            .as_ref()
            .unwrap()
            .query_row(
                "SELECT CAST(json_serialize_sql(CAST(? AS VARCHAR)) AS VARCHAR)",
                [sql],
                |r| r.get(0),
            )
            .map_err(|e| {
                Error::new(
                    "invalid_sql",
                    format!("The query could not be checked: {e}"),
                )
            })?
    };
    if !tree.starts_with("{\"error\":false,") {
        let error: Json = serde_json::from_str(&tree).unwrap_or_default();
        let message = error["error_message"]
            .as_str()
            .unwrap_or("Unreadable query");
        // Only SELECT statements serialize, so anything else is a write or a command.
        return Err(if error["error_type"] == "parser" {
            Error::new("invalid_sql", message)
        } else {
            violation("Only one analytical SELECT/WITH query is accepted")
        });
    }
    walk(&tree, extra)
}

/// Walks the tree with an explicit stack, because it nests about three levels per operator.
fn walk(tree: &str, extra: &str) -> Result<()> {
    let malformed = || Error::new("invalid_sql", "The query could not be checked");
    let bytes = tree.as_bytes();
    let mut stack: Vec<Frame> = Vec::new();
    let (mut at, mut statements) = (0, 0);
    while at < bytes.len() {
        match bytes[at] {
            b'{' | b'[' => {
                let object = bytes[at] == b'{';
                let mut parent_key = String::new();
                if let Some(top) = stack.last_mut() {
                    if top.object {
                        parent_key = top.key.take().ok_or_else(malformed)?;
                        if parent_key == "type" {
                            return Err(malformed());
                        }
                        // Time travel reads another version of the library.
                        if parent_key == "at_clause" {
                            top.has_at_clause = true;
                        }
                    } else if object && top.parent_key == "statements" && stack.len() == 2 {
                        statements += 1;
                    }
                }
                stack.push(Frame {
                    object,
                    parent_key,
                    ..Default::default()
                });
                at += 1;
            }
            b'}' | b']' => {
                let frame = stack.pop().ok_or_else(malformed)?;
                if frame.object {
                    node(&frame, extra)?;
                }
                at += 1;
            }
            b'"' => {
                let start = at;
                at += 1;
                while *bytes.get(at).ok_or_else(malformed)? != b'"' {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
                at += 1;
                let value: String =
                    serde_json::from_str(&tree[start..at]).map_err(|_| malformed())?;
                let top = stack.last_mut().ok_or_else(malformed)?;
                if top.object {
                    match top.key.take() {
                        None => top.key = Some(value),
                        Some(key) => top.strings.push((key, value)),
                    }
                }
            }
            b',' | b':' | b' ' | b'\n' | b'\r' | b'\t' => at += 1,
            _ => {
                // true, false, null or a number
                while at < bytes.len() && !matches!(bytes[at], b',' | b'}' | b']') {
                    at += 1;
                }
                if let Some(top) = stack.last_mut().filter(|f| f.object) {
                    if top.key.take().as_deref() == Some("type") {
                        return Err(malformed());
                    }
                }
            }
        }
    }
    if !stack.is_empty() {
        return Err(malformed());
    }
    if statements != 1 {
        return Err(violation("Exactly one analytical query is required"));
    }
    Ok(())
}

fn node(node: &Frame, extra: &str) -> Result<()> {
    let class = node.get("class");
    let kind = node.get("type");
    if let Some(name) = class
        .filter(|c| !listed(CLASSES, c))
        .or(kind.filter(|k| !listed(NODES, k)))
    {
        return Err(violation(format!(
            "{name} is not supported in analytical queries"
        )));
    }
    if class.is_some() && kind.is_none() {
        return Err(violation("The query uses unsupported syntax"));
    }
    if node.has_at_clause {
        return Err(violation(
            "Earlier versions of the library cannot be queried",
        ));
    }
    let unqualified = || node.get("schema") == Some("") && node.get("catalog") == Some("");
    if matches!(class, Some("FUNCTION" | "WINDOW")) || node.get("function_name").is_some() {
        let name = node
            .get("function_name")
            .ok_or_else(|| violation("The query uses unsupported syntax"))?
            .to_ascii_lowercase();
        if !unqualified()
            || !(listed(FUNCTIONS, &name) || listed(SYNTAX, &name) || listed(extra, &name))
        {
            return Err(violation(format!(
                "Function {name} is outside the supported analytical capabilities"
            )));
        }
    }
    if class == Some("TYPE") && !unqualified() {
        return Err(violation("Qualified types are not supported"));
    }
    Ok(())
}
pub fn encode(value: Value) -> Result<Json> {
    Ok(match value {
        Value::Null => Json::Null,
        Value::Boolean(x) => json!(x),
        Value::TinyInt(x) => json!(x),
        Value::SmallInt(x) => json!(x),
        Value::Int(x) => json!(x),
        Value::UTinyInt(x) => json!(x),
        Value::USmallInt(x) => json!(x),
        Value::UInt(x) => json!(x),
        Value::BigInt(x) => json!(x.to_string()),
        Value::UBigInt(x) => json!(x.to_string()),
        Value::HugeInt(x) => json!(x.to_string()),
        Value::UHugeInt(x) => json!(x.to_string()),
        Value::Decimal(x) => json!(x.to_string()),
        Value::Text(x) => json!(x),
        Value::Blob(x) => json!(base64::engine::general_purpose::STANDARD.encode(x)),
        Value::Float(x) => float_json(x as f64),
        Value::Double(x) => float_json(x),
        Value::List(x) | Value::Array(x) => {
            Json::Array(x.into_iter().map(encode).collect::<Result<_>>()?)
        }
        _ => {
            return Err(Error::new(
                "unsupported_result_type",
                "Cast this output to a supported scalar or list type",
            ));
        }
    })
}
fn float_json(x: f64) -> Json {
    if x.is_nan() {
        json!("NaN")
    } else if x == f64::INFINITY {
        json!("Infinity")
    } else if x == f64::NEG_INFINITY {
        json!("-Infinity")
    } else {
        json!(x)
    }
}
pub struct Snapshot {
    pub(crate) conn: Connection,
    // Fields drop in declaration order: close DuckDB before deleting its spill files.
    _spill: tempfile::TempDir,
    _lifecycle: locking::Lock,
    pub snapshot_id: String,
}

/// Direct observation scans avoid constructing the wide raw view.
#[derive(Default)]
pub struct ObservationFilter<'a> {
    pub source_id: Option<&'a str>,
    pub field_id: Option<&'a str>,
    /// Inclusive lower bound and exclusive upper bound, in original microseconds.
    pub time_range: Option<(i64, i64)>,
}

fn generated_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
impl Library {
    pub fn snapshot(&self, c: &Control) -> Result<Snapshot> {
        self.snapshot_with_memory(c, "2GB")
    }

    fn snapshot_with_memory(&self, c: &Control, memory_limit: &str) -> Result<Snapshot> {
        c.check()?;
        let lifecycle = self.lifecycle(c)?;
        // Declare before conn so initialization failures also close DuckDB first.
        let spill = tempfile::Builder::new()
            .prefix("hawk-scope-query-")
            .tempdir()?;
        let conn = self.connect_query(c, spill.path(), memory_limit)?;
        let watchdog = InterruptGuard::start(&conn, c)?;
        let result = (|| -> Result<String> {
            conn.execute_batch("BEGIN")?;
            c.check()?;
            let snapshot_id: String = conn.query_row(
                "SELECT CAST(modified_sequence AS VARCHAR) FROM catalog.library",
                [],
                |r| r.get(0),
            )?;
            super::publication::require(&conn)?;
            for robot in conn
                .prepare("SELECT id FROM catalog.robots ORDER BY id")?
                .query_map([], |r| r.get::<_, String>(0))?
            {
                super::publication::validate_recorded(&conn, &robot?, c)?;
            }
            c.check()?;
            conn.execute_batch(
                "SET search_path='lake.main,lake.observations,lake.signals,lake.epochs,lake.raw'",
            )?;
            c.check()?;
            conn.execute_batch(&format!("SET allowed_directories=[{}]; SET enable_external_access=false; SET lock_configuration=true;",path_sql(&self.root.join("data"))))?;
            Ok(snapshot_id)
        })();
        drop(watchdog);
        let snapshot_id = c.check().and(result)?;
        Ok(Snapshot {
            conn,
            _spill: spill,
            _lifecycle: lifecycle,
            snapshot_id,
        })
    }
    pub fn query(&self, sql: &str, limits: Limits, c: &Control) -> Result<QueryResult> {
        let started = std::time::Instant::now();
        let result = (|| {
            validate(sql)?;
            let snapshot = self.snapshot(c)?;
            #[cfg(all(test, feature = "desktop"))]
            test_gate::pause(&self.root, &snapshot.snapshot_id, c)?;
            snapshot.execute(sql, limits, c)
        })();
        crate::diagnostics::log(
            if result.is_ok() { "DEBUG" } else { "ERROR" },
            json!({
                "event": "query_finished", "elapsed_seconds": started.elapsed().as_secs_f64(),
                "rows": result.as_ref().ok().map(|r| r.rows.len()),
                "complete": result.as_ref().ok().map(|r| r.complete),
                "error_code": result.as_ref().err().map(|e| &e.code),
            })
            .to_string(),
        );
        result
    }
}
impl Snapshot {
    pub fn observations(
        &self,
        robot: &str,
        filter: ObservationFilter<'_>,
        limits: Limits,
        c: &Control,
    ) -> Result<QueryResult> {
        if !generated_id(robot) {
            return Err(Error::new("invalid_arguments", "Invalid robot identifier"));
        }
        let mut predicates = Vec::new();
        if let Some(source) = filter.source_id {
            predicates.push(format!("source_id={}", literal(source)));
        }
        if let Some(field) = filter.field_id {
            predicates.push(format!("field_id={}", literal(field)));
        }
        if let Some((start, end)) = filter.time_range {
            if start > end {
                return Err(Error::new(
                    "invalid_arguments",
                    "Time range ends before it starts",
                ));
            }
            predicates.push(format!("source_time_us>={start} AND source_time_us<{end}"));
        }
        let condition = if predicates.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", predicates.join(" AND "))
        };
        self.execute(&format!("SELECT * FROM lake.telemetry.robot_{robot}{condition} ORDER BY source_id,source_sequence"), limits, c)
    }

    pub fn signals(
        &self,
        robot: Option<&str>,
        c: &Control,
    ) -> Result<Vec<super::mappings::Signal>> {
        let interrupt = InterruptGuard::start(&self.conn, c)?;
        let result = (|| {
            if let Some(robot) = robot {
                let count: i64 = self.conn.query_row(
                    "SELECT count(*) FROM catalog.robots WHERE id=?",
                    [robot],
                    |r| r.get(0),
                )?;
                if count != 1 {
                    return Err(Error::new("missing_entity", "Robot does not exist"));
                }
            }
            super::mappings::read_signals(&self.conn, robot)
        })();
        drop(interrupt);
        c.check().and(result)
    }

    pub fn execute(&self, sql: &str, limits: Limits, c: &Control) -> Result<QueryResult> {
        self.execute_identified(sql, limits, c, id())
    }
    pub(crate) fn execute_identified(
        &self,
        sql: &str,
        limits: Limits,
        c: &Control,
        run_id: String,
    ) -> Result<QueryResult> {
        Self::execute_on(&self.conn, &self.snapshot_id, sql, limits, c, run_id)
    }

    pub(crate) fn execute_on(
        conn: &Connection,
        snapshot_id: &str,
        sql: &str,
        limits: Limits,
        c: &Control,
        run_id: String,
    ) -> Result<QueryResult> {
        validate(sql)?;
        c.check()?;
        if limits.rows == 0
            || limits.rows > 1_000_000
            || limits.bytes < 1024
            || limits.bytes > 64 * 1024 * 1024
        {
            return Err(Error::new(
                "invalid_arguments",
                "Rows must be 1–1000000 and bytes 1024–67108864",
            ));
        }
        let watchdog = InterruptGuard::start(conn, c)?;
        let result = (|| -> Result<QueryResult> {
            let bind_started = Instant::now();
            let prepared = conn.prepare(sql);
            crate::diagnostics::log("DEBUG", json!({"event":"query_bind", "elapsed_seconds":bind_started.elapsed().as_secs_f64(), "success":prepared.is_ok()}).to_string());
            let mut stmt = prepared.map_err(|e| {
                Error::new(
                    "invalid_sql",
                    format!("{e}\nCheck the table and column names in the current catalog."),
                )
            })?;
            // duckdb-rs 1.20000.1: stream_arrow executes the statement with
            // duckdb_execute_prepared_streaming. Dropping its unconsumed handle
            // leaves the result on Statement; raw_query only creates Rows over
            // that result, without execution or Arrow column-name rewriting.
            let execution_started = Instant::now();
            let execution = stmt.stream_arrow([]).map(drop);
            crate::diagnostics::log("DEBUG", json!({"event":"query_native_execute", "elapsed_seconds":execution_started.elapsed().as_secs_f64(), "success":execution.is_ok()}).to_string());
            execution?;
            let mut cursor = stmt.raw_query();
            let statement = cursor.as_ref().unwrap();
            let columns = (0..statement.column_count())
                .map(|i| {
                    let logical_type = logical_name(&statement.column_logical_type(i));
                    let encoding = if logical_type.contains("BIGINT")
                        || logical_type.contains("HUGEINT")
                        || logical_type.contains("DECIMAL")
                    {
                        "decimal-string"
                    } else if logical_type.contains("BLOB") {
                        "base64"
                    } else {
                        "json"
                    };
                    Column {
                        name: statement.column_name(i).unwrap().clone(),
                        logical_type,
                        encoding,
                    }
                })
                .collect::<Vec<_>>();
            // duckdb-rs documents lost child metadata for nested UHUGEINT.
            // Fail explicitly instead of emitting a signed/wrapped list value.
            if columns.iter().any(|c| {
                c.logical_type.contains("ARRAY")
                    || (c.logical_type.contains("UHUGEINT") && c.logical_type.ends_with("[]"))
            }) {
                return Err(Error::new(
                    "unsupported_result_type",
                    "Fixed-size ARRAY and nested UHUGEINT results are not supported losslessly; cast to a LIST of supported values or VARCHAR",
                ));
            }
            let mut output = QueryResult {
                history_save: None,
                columns,
                rows: Vec::new(),
                complete: true,
                snapshot_id: snapshot_id.to_owned(),
                run_id: run_id.clone(),
                limit_reason: None,
            };
            let serialized_size = |value: &QueryResult| -> Result<usize> {
                Ok(serde_json::to_vec(value)
                    .map_err(|e| Error::new("serialization", e))?
                    .len())
            };
            // Reserve the larger metadata shape so adding a truncation reason
            // cannot make the returned QueryResult exceed its byte budget.
            let mut size = serialized_size(&output)?;
            output.complete = false;
            for reason in [
                json!({"kind":"rows","limit":limits.rows}),
                json!({"kind":"bytes","limit":limits.bytes}),
            ] {
                output.limit_reason = Some(reason);
                size = size.max(serialized_size(&output)?);
            }
            output.complete = true;
            output.limit_reason = None;
            if size > limits.bytes {
                return Err(Error::new(
                    "result_limit",
                    "Query result metadata exceeds byte limit",
                ));
            }
            while let Some(row) = cursor.next()? {
                c.check()?;
                if output.rows.len() == limits.rows {
                    output.limit_reason = Some(json!({"kind":"rows","limit":limits.rows}));
                    break;
                }
                let values = (0..output.columns.len())
                    .map(|i| encode(row.get::<_, Value>(i)?))
                    .collect::<Result<Vec<_>>>()?;
                let bytes = serde_json::to_vec(&values)
                    .map_err(|e| Error::new("serialization", e))?
                    .len()
                    + usize::from(!output.rows.is_empty());
                if size + bytes > limits.bytes {
                    output.limit_reason = Some(json!({"kind":"bytes","limit":limits.bytes}));
                    break;
                }
                size += bytes;
                output.rows.push(values);
            }
            output.complete = output.limit_reason.is_none();
            Ok(output)
        })();
        drop(watchdog);
        let result = c.check().and(result);
        result.map_err(|mut e| {
            e.details = Some(json!({"run_id":run_id,"snapshot_id":snapshot_id}));
            e
        })
    }
}
impl Drop for Snapshot {
    fn drop(&mut self) {
        let _ = self.conn.execute_batch("ROLLBACK");
    }
}

fn logical_name(t: &duckdb::core::LogicalTypeHandle) -> String {
    use duckdb::core::LogicalTypeId;
    match t.id() {
        LogicalTypeId::List => format!("{}[]", logical_name(&t.child(0))),
        LogicalTypeId::Decimal => format!("DECIMAL({},{})", t.decimal_width(), t.decimal_scale()),
        other => format!("{other:?}").to_uppercase(),
    }
}

#[cfg(test)]
use crate::core as interpretation_core;
#[cfg(test)]
#[path = "../../tests/common/interpretation_fixture.rs"]
mod registration_fixture;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checker_accepts_engine_syntax_and_rejects_everything_else() {
        let deep_sum = format!("SELECT {} FROM t", vec!["a"; 300].join("+"));
        for sql in [
            "SELECT last_value(x IGNORE NULLS) OVER (ORDER BY t) FROM s",
            "SELECT * FROM g ASOF JOIN signals.\"148\" f ON g.t >= f.source_time_us",
            "SELECT * FROM g ASOF LEFT JOIN f ON g.k = f.k AND g.t > f.t",
            "WITH f AS (SELECT * FROM s), t AS (SELECT unnest(range(min(u), max(u), 20000)) AS t FROM f) SELECT count(*), avg(f.v) FROM t ASOF JOIN f ON t.t >= f.u",
            "SELECT 1;",
            "/* note */ SELECT '; DROP TABLE t' -- trailing",
            "SELECT -a, a+b, a%b, a||b, a LIKE 'x', a NOT ILIKE 'x' ESCAPE '!' FROM t",
            "SELECT extract(epoch FROM a), position('a' IN b), CAST(a AS INT), a::BIGINT, [1,2], b[1:2], INTERVAL 5 SECOND FROM t",
            "SELECT a IN (1,2), a BETWEEN 1 AND 2, a IS DISTINCT FROM 1, NOT a, coalesce(a, 0) FROM t",
            "WITH RECURSIVE r AS (SELECT 1 AS x UNION ALL SELECT x+1 FROM r WHERE x<3) SELECT * FROM r",
            "SELECT a, sum(b) FILTER (WHERE b>0) FROM t GROUP BY ALL HAVING sum(b)>1 ORDER BY 1 DESC NULLS LAST LIMIT 5 OFFSET 1",
            "SELECT row_number() OVER w FROM t WINDOW w AS (ORDER BY a) QUALIFY true",
            "SELECT * EXCLUDE (a) FROM a JOIN b USING(x) LEFT JOIN c ON true CROSS JOIN d",
            "SELECT * FROM range(3)",
            "SELECT ?",
            &deep_sum,
        ] {
            assert!(validate(sql).is_ok(), "{sql}: {:?}", validate(sql));
        }
        for sql in [
            "WITH a AS (DELETE FROM t RETURNING *) SELECT * FROM a",
            "WITH a AS (INSERT INTO t VALUES (1) RETURNING *) SELECT * FROM a",
            "WITH a AS (UPDATE t SET x=1 RETURNING *) SELECT * FROM a",
            "SELECT * FROM (WITH a AS (DELETE FROM t RETURNING *) SELECT * FROM a)",
            "SELECT (WITH a AS (DELETE FROM t RETURNING x) SELECT x FROM a)",
            "INSERT INTO t VALUES (1)",
            "DELETE FROM t",
            "CREATE TABLE t AS SELECT 1",
            "DROP VIEW signals.robot",
            "COPY t TO 'x.csv'",
            "ATTACH 'x.db'",
            "USE other",
            "BEGIN",
            "PRAGMA version",
            "SET threads=1",
            "INSTALL httpfs",
            "LOAD json",
            "CALL lake.snapshots()",
            "EXPLAIN ANALYZE SELECT 1",
            "SELECT 1; SELECT 2",
            "SELECT 1; DROP TABLE t",
            "",
            "-- only a comment",
            "SELECT 1\0; DROP TABLE t",
            "SELECT 1 INTO x",
            "DESCRIBE t",
            "SHOW TABLES",
            "SELECT * FROM (DESCRIBE t)",
            "SELECT * FROM t AT (VERSION => 1)",
            "SELECT getenv('PATH')",
            "SELECT \"getenv\"('PATH')",
            "SELECT 'PATH'.getenv()",
            "SELECT system.main.getenv('PATH')",
            "SELECT main.sum(1)",
            "SELECT main.row_number() OVER ()",
            "SELECT sum(a) OVER (ORDER BY getenv('X')) FROM t",
            "SELECT sum(a) FILTER (getenv('X')='1') FROM t",
            "SELECT 1 LIMIT (SELECT getenv('X'))",
            "SELECT * REPLACE (getenv('X') AS a) FROM t",
            "SELECT a[getenv('X')] FROM t",
            "SELECT * FROM (VALUES (getenv('X')))",
            "SELECT current_setting('home_directory')",
            "SELECT json_serialize_sql('SELECT 1')",
            "SELECT * FROM query('SELECT 1')",
            "SELECT * FROM read_json('x.json')",
            "SELECT * FROM read_parquet('x.parquet')",
            "SELECT * FROM glob('*')",
            "SELECT * FROM sqlite_query('c', 'SELECT 1')",
            "SELECT * FROM signals.\"148\"(['a'])",
            "SELECT * FROM duckdb_secrets()",
        ] {
            assert!(validate(sql).is_err(), "accepted {sql:?}");
        }
        let error = validate("WITH a AS (DELETE FROM t RETURNING *) SELECT * FROM a").unwrap_err();
        assert_eq!(error.code, "read_only_violation");
        assert_eq!(
            validate("SELECT 1; SELECT 2").unwrap_err().code,
            "read_only_violation"
        );
        assert_eq!(validate("SELEC 1").unwrap_err().code, "invalid_sql");
        assert_eq!(
            validate(&"x".repeat(MAX_SQL_BYTES + 1)).unwrap_err().code,
            "invalid_sql"
        );
    }

    #[test]
    fn historical_memory_relations_are_not_synthesized() {
        let root = tempfile::tempdir().unwrap();
        let library = Library::open(root.path()).unwrap();
        let c = Control::default();
        let robot = library.create_robot("Robot", 2026, None, &c).unwrap();
        for relation in [
            format!("raw.robot_{robot}"),
            "epochs.robot".into(),
            "observations.robot".into(),
            "signals.robot".into(),
        ] {
            assert!(
                library
                    .query(
                        &format!("SELECT * FROM lake.{relation}"),
                        Limits::default(),
                        &c
                    )
                    .is_ok()
            );
            assert_eq!(
                library
                    .query(
                        &format!("SELECT * FROM memory.{relation}"),
                        Limits::default(),
                        &c
                    )
                    .unwrap_err()
                    .code,
                "invalid_sql"
            );
        }
    }

    #[test]
    fn readable_signal_registration_measurements() {
        // Bounded metadata/telemetry fixtures: compare durable binding costs,
        // not a throughput benchmark or a production latency assertion.
        for (shape, sessions, width, robots) in [
            ("one", 1, 2, 1),
            ("several", 3, 2, 1),
            ("wide", 1, 12, 1),
            ("many_robots", 1, 2, 8),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let library = Library::open(temp.path()).unwrap();
            let c = Control::new(Duration::from_secs(30));
            let mut ids = Vec::new();
            for index in 0..robots {
                ids.push(
                    library
                        .create_robot(&format!("Robot {index}"), 2026, None, &c)
                        .unwrap(),
                );
            }
            let robot = &ids[0];
            for (index, unrelated) in ids.iter().enumerate().skip(1) {
                let path = temp.path().join(format!("unrelated{index}.wpilog"));
                registration_fixture::integers(
                    &path,
                    &[(1, 10, index as i64), (2, 20, index as i64 + 1)],
                );
                registration_fixture::import(
                    &library,
                    &path,
                    unrelated,
                    super::super::import::ImportDestination::CreateSession {
                        label: "Unrelated".into(),
                    },
                );
            }
            let mut first = String::new();
            for session in 0..sessions {
                let path = temp.path().join(format!("sample{session}.wpilog"));
                let names = (0..width).map(|i| format!("Value {i}")).collect::<Vec<_>>();
                let fields = names
                    .iter()
                    .map(|n| (n.as_str(), "int64"))
                    .collect::<Vec<_>>();
                let observations = (0..width)
                    .map(|i| {
                        (
                            (i + 1) as u32,
                            (i + session * 100) as u64,
                            (i as i64).to_le_bytes().to_vec(),
                        )
                    })
                    .collect::<Vec<_>>();
                registration_fixture::write(&path, &fields, &observations);
                let source = registration_fixture::import(
                    &library,
                    &path,
                    robot,
                    super::super::import::ImportDestination::CreateSession {
                        label: format!("Session {session}"),
                    },
                );
                if first.is_empty() {
                    first = registration_fixture::field(&library, &source, "Value 0")[2..].into();
                }
            }
            {
                let c = Control::new(Duration::from_secs(30));
                let conn = library.connect(false, &c).unwrap();
                conn.execute_batch("BEGIN").unwrap();
                // A metadata-conflicting mapping exposes a qualified readable name.
                conn.execute_batch(&format!("INSERT INTO catalog.signals VALUES ('00000000000000000000000000000001','{robot}','session_key',1); INSERT INTO catalog.signal_fields VALUES ('00000000000000000000000000000001','{first}');")).unwrap();
                super::super::names::publish(&conn, &c).unwrap();
                super::super::publication::publish(&conn, robot, &c).unwrap();
                conn.execute_batch("COMMIT").unwrap();
            }
            let mut expected = None;
            for readable in [false, true] {
                let c = Control::new(Duration::from_secs(30));
                let snapshot = library.snapshot(&c).unwrap();
                let sql = if readable {
                    "SELECT source_time_us, \"signal:session_key\" FROM signals.\"Robot 0\" ORDER BY source_time_us, \"signal:session_key\" NULLS LAST".to_owned()
                } else {
                    "SELECT source_time_us, \"signal:session_key\" FROM lake.signals.\"Robot 0\" ORDER BY source_time_us, \"signal:session_key\" NULLS LAST".to_owned()
                };
                assert_eq!(snapshot.conn.query_row("SELECT count(*) FROM duckdb_views() WHERE database_name='memory' AND schema_name IN ('raw','epochs','observations','signals')", [], |r| r.get::<_,i64>(0)).unwrap(), 0);
                let planning_control = Control::new(Duration::from_secs(30));
                let planning_interrupt =
                    InterruptGuard::start(&snapshot.conn, &planning_control).unwrap();
                let start = Instant::now();
                let statement = snapshot.conn.prepare(&sql).unwrap();
                let planning = start.elapsed();
                drop(statement);
                drop(planning_interrupt);
                planning_control.check().unwrap();
                let before: i64 = snapshot
                    .conn
                    .query_row(
                        "SELECT coalesce(sum(memory_usage_bytes),0)::BIGINT FROM duckdb_memory()",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                let start = Instant::now();
                let rows = snapshot
                    .execute(
                        &sql,
                        Limits::default(),
                        &Control::new(Duration::from_secs(30)),
                    )
                    .unwrap()
                    .rows;
                let execution = start.elapsed();
                let after: i64 = snapshot
                    .conn
                    .query_row(
                        "SELECT coalesce(sum(memory_usage_bytes),0)::BIGINT FROM duckdb_memory()",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(rows.len(), (sessions * width) as usize);
                if let Some(expected) = &expected {
                    assert_eq!(&rows, expected);
                } else {
                    expected = Some(rows);
                }
                let profile_control = Control::new(Duration::from_secs(30));
                let profile_interrupt =
                    InterruptGuard::start(&snapshot.conn, &profile_control).unwrap();
                let explain = snapshot
                    .conn
                    .prepare(&format!("EXPLAIN (ANALYZE, FORMAT JSON) {sql}"))
                    .unwrap()
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                    .unwrap()
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap();
                drop(profile_interrupt);
                profile_control.check().unwrap();
                println!(
                    "MEASUREMENT shape={shape} sessions={sessions} fields={} robots={robots} observations={} readable={readable} planning_us={} execution_us={} retained_memory_before={before} retained_memory_after={after} peak_memory=see_profile_if_reported scan_volume=profile_operator_rows_scanned",
                    sessions * width,
                    sessions * width,
                    planning.as_micros(),
                    execution.as_micros()
                );
                println!(
                    "EXPLAIN_ANALYZE {shape} readable={readable} {}",
                    explain[0].1
                );
            }
            if shape == "one" {
                let conn = library
                    .connect(false, &Control::new(Duration::from_secs(30)))
                    .unwrap();
                conn.execute_batch("BEGIN; UPDATE catalog.sources SET decoder='unsupported'; DELETE FROM catalog.session_references; DELETE FROM catalog.alignments; COMMIT")
                    .unwrap();
                drop(conn);
                let c = Control::new(Duration::from_secs(30));
                assert_eq!(
                    library
                        .query(
                            "SELECT count(*) FROM signals.\"Robot 0\"",
                            Limits::default(),
                            &c
                        )
                        .unwrap()
                        .rows,
                    vec![vec![json!("0")]]
                );
                assert_eq!(
                    library
                        .query(
                            "SELECT count(*) FROM observations.\"Robot 0\"",
                            Limits::default(),
                            &c
                        )
                        .unwrap()
                        .rows,
                    vec![vec![json!("2")]]
                );
            }
        }
    }

    #[test]
    fn query_spill_is_bounded_isolated_and_cleaned() {
        let directory = tempfile::tempdir().unwrap();
        let library = Library::open(directory.path()).unwrap();
        let c = Control::new(Duration::from_secs(30));
        library.create_robot("Spill", 2026, None, &c).unwrap();
        let snapshot = library.snapshot_with_memory(&c, "128MiB").unwrap();
        let sibling = library.snapshot(&c).unwrap();
        let path = snapshot._spill.path().to_owned();
        assert_ne!(path, sibling._spill.path());
        let budget: String = snapshot
            .conn
            .query_row(
                "SELECT current_setting('max_temp_directory_size')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(budget, "10.0 GiB");
        // DuckDB may release spill files before handing the first batch back.
        // Observe the private directory during execution, not only afterward.
        std::thread::scope(|scope| {
            let (finished, receiver) = std::sync::mpsc::channel::<()>();
            let observed_path = &path;
            let observer = scope.spawn(move || {
                let mut peak = 0;
                while matches!(
                    receiver.recv_timeout(Duration::from_millis(1)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    let files = std::fs::read_dir(observed_path)
                        .unwrap()
                        .filter_map(|entry| entry.ok())
                        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "tmp"))
                        .count();
                    peak = peak.max(files);
                }
                peak
            });
            let result = (|| -> duckdb::Result<bool> {
                let mut statement = snapshot.conn.prepare(
                    "SELECT i, md5(CAST(i AS VARCHAR)) || md5(CAST(i+1 AS VARCHAR)) || md5(CAST(i+2 AS VARCHAR)) || md5(CAST(i+3 AS VARCHAR)) AS payload FROM range(2000000) r(i) ORDER BY payload"
                )?;
                let mut stream = statement.stream_arrow([])?;
                Ok(stream.next().transpose()?.is_some())
            })();
            drop(finished);
            let spilled = observer.join().unwrap();
            assert!(result.unwrap());
            assert!(spilled > 0, "query must actually spill to disk");
        });
        assert_eq!(
            snapshot
                .execute(
                    "COPY (SELECT 1) TO 'forbidden.csv'",
                    Limits::default(),
                    &Control::new(Duration::from_secs(5))
                )
                .unwrap_err()
                .code,
            "read_only_violation"
        );
        drop(snapshot);
        assert!(!path.exists());
        assert!(sibling._spill.path().exists());
        let sibling_path = sibling._spill.path().to_owned();
        assert_eq!(
            sibling
                .execute(
                    "SELECT 1 / CAST('bad' AS INTEGER)",
                    Limits::default(),
                    &Control::new(Duration::from_secs(5))
                )
                .unwrap_err()
                .code,
            "database"
        );
        drop(sibling);
        assert!(!sibling_path.exists());
    }

    #[test]
    fn filled_values_preserve_nested_null_payloads() {
        let directory = tempfile::tempdir().unwrap();
        let library = Library::open(directory.path()).unwrap();
        let c = Control::new(Duration::from_secs(30));
        let robot = library.create_robot("Nested", 2026, None, &c).unwrap();
        let source = id();
        let array = id();
        let integer = id();
        let decoder = super::super::import::DECODER;
        let conn = library.connect(false, &c).unwrap();
        conn.execute_batch(&format!("BEGIN;
            INSERT INTO catalog.sessions VALUES ('session','{robot}','practice',NULL,NULL,NULL,'Nested',1);
            INSERT INTO catalog.recordings VALUES ('recording','session','source','unknown');
            INSERT INTO catalog.sources VALUES ('{source}','{robot}','recording','hash','original','{decoder}',256,1,1,'token',2);
            INSERT INTO catalog.fields VALUES ('{array}','{robot}','{source}',1,0,'array','double[]','f_{array}',''),('{integer}','{robot}','{source}',2,0,'integer','int64','f_{integer}','');
            INSERT INTO catalog.raw_columns VALUES ('{array}','{robot}',0),('{integer}','{robot}',1);
            INSERT INTO telemetry.robot_{robot} (source_id,field_id,source_sequence,source_time_us,value_double_list,value_bigint) VALUES ('{source}','{array}',0,10,[NULL,2.5],NULL),('{source}','{integer}',1,20,NULL,7);")).unwrap();
        super::super::names::publish(&conn, &c).unwrap();
        super::super::alignment::recompute(&conn, "session", &c).unwrap();
        super::super::publication::publish(&conn, &robot, &c).unwrap();
        conn.execute_batch("COMMIT").unwrap();
        drop(conn);
        let _ = (&integer, &robot);
        let result = library
            .query(
                "SELECT \"array\",array_origin_time_us FROM lake.signals.nested WHERE source_time_us=20",
                Limits::default(),
                &c,
            )
            .unwrap();
        assert_eq!(result.rows, vec![vec![json!([null, 2.5]), json!("10")]]);
    }

    #[test]
    fn payload_width_stays_constant_across_distinct_source_schemas() {
        let temp = tempfile::tempdir().unwrap();
        let library = Library::open(temp.path()).unwrap();
        let c = Control::default();
        let robot = library.create_robot("Growth", 2026, None, &c).unwrap();
        let mut sql = String::from(
            "BEGIN; INSERT INTO catalog.recordings VALUES ('recording','session','source','unaligned');",
        );
        let mut fields = Vec::new();
        for sequence in 0..10 {
            let source = format!("{:032x}", 100 - sequence);
            let field = id();
            sql.push_str(&format!("INSERT INTO catalog.sources VALUES ('{source}','{robot}','recording','hash-{sequence}','original','decoder',1,1,{sequence},'token-{sequence}',1);
                INSERT INTO catalog.fields VALUES ('{field}','{robot}','{source}',1,0,'Field {sequence}','double','f_{field}','');
                INSERT INTO catalog.raw_columns VALUES ('{field}','{robot}',{sequence});
                INSERT INTO telemetry.robot_{robot} (source_id,field_id,source_sequence,source_time_us,value_double) VALUES ('{source}','{field}',0,7,{sequence}.5);"));
            fields.push(field);
        }
        sql.push_str(&format!("INSERT INTO catalog.sessions VALUES ('session','{robot}','practice',NULL,NULL,NULL,'Growth',1);"));
        let conn = library.connect(false, &c).unwrap();
        conn.execute_batch(&sql).unwrap();
        super::super::names::publish(&conn, &c).unwrap();
        super::super::publication::publish(&conn, &robot, &c).unwrap();
        conn.execute_batch("COMMIT").unwrap();
        drop(conn);
        let snapshot = library.snapshot(&c).unwrap();
        let limits = Limits::default();
        let width = snapshot.execute(&format!("SELECT count(*) FROM information_schema.columns WHERE table_catalog='lake' AND table_schema='telemetry' AND table_name='robot_{robot}'"), limits, &c).unwrap();
        assert_eq!(width.rows[0][0], "15");
        let result = snapshot
            .execute(
                &format!(
                    "SELECT f_{},f_{} FROM lake.raw.robot_{robot}",
                    fields[0], fields[9]
                ),
                limits,
                &c,
            )
            .unwrap();
        assert_eq!(result.rows.len(), 10);
        assert_eq!(
            result.rows.iter().filter(|row| !row[0].is_null()).count(),
            1
        );
        assert_eq!(
            result.rows.iter().filter(|row| !row[1].is_null()).count(),
            1
        );
        let full = snapshot
            .execute(&format!("SELECT * FROM lake.raw.robot_{robot}"), limits, &c)
            .unwrap();
        assert_eq!(full.columns.len(), 16);
        assert_eq!(
            full.columns
                .iter()
                .skip(6)
                .map(|c| c.name.clone())
                .collect::<Vec<_>>(),
            fields.iter().map(|f| format!("f_{f}")).collect::<Vec<_>>()
        );
    }

    #[test]
    fn durable_raw_preserves_sparse_rows_and_held_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let library = Library::open(temp.path()).unwrap();
        let c = Control::default();
        let robot = library.create_robot("Payload", 2026, None, &c).unwrap();
        let _other = library.create_robot("Unrelated", 2026, None, &c).unwrap();
        let integer = id();
        let list = id();
        let source = id();
        {
            let conn = library.connect(false, &c).unwrap();
            conn.execute_batch(&format!("BEGIN;
                INSERT INTO catalog.recordings VALUES ('recording','session','source','unaligned');
                INSERT INTO catalog.sources VALUES ('{source}','{robot}','recording','hash','original','decoder',1,1,1,'token',4);
                INSERT INTO catalog.fields VALUES ('{integer}','{robot}','{source}',1,0,'Integer','int64','f_{integer}',''),('{list}','{robot}','{source}',2,1,'List','double[]','f_{list}','');
                INSERT INTO catalog.raw_columns VALUES ('{integer}','{robot}',0),('{list}','{robot}',1);
                INSERT INTO telemetry.robot_{robot} (source_id,field_id,source_sequence,source_time_us,value_bigint,value_double_list) VALUES
                ('{source}','{integer}',0,7,9007199254740993,NULL),
                ('{source}','{list}',1,7,NULL,[]),
                ('{source}','{integer}',2,7,9007199254740993,NULL),
                ('{source}','{list}',3,8,NULL,[1.25,2.5]); INSERT INTO catalog.sessions VALUES ('session','{robot}','practice',NULL,NULL,NULL,'Payload',1);")).unwrap();
            super::super::names::publish(&conn, &c).unwrap();
            super::super::publication::publish(&conn, &robot, &c).unwrap();
            conn.execute_batch("COMMIT").unwrap();
        }
        let snapshot = library.snapshot(&c).unwrap();
        let limits = Limits::default();
        let views = || {
            snapshot.execute("SELECT table_name FROM information_schema.views WHERE table_catalog='memory' AND table_schema='raw'", limits, &c).unwrap()
        };
        assert!(views().rows.is_empty());
        let result = snapshot.execute(&format!("SELECT f_{integer},f_{list},_hs_source_sequence FROM lake.raw.robot_{robot} ORDER BY _hs_source_sequence"), limits, &c).unwrap();
        assert_eq!(result.rows.len(), 4);
        assert_eq!(
            result.rows[0],
            vec![json!("9007199254740993"), Json::Null, json!("0")]
        );
        assert_eq!(result.rows[1], vec![Json::Null, json!([]), json!("1")]);
        assert_eq!(result.rows[2][0], result.rows[0][0]);
        assert_eq!(result.rows[3][1], json!([1.25, 2.5]));
        assert!(views().rows.is_empty());
        let counts = snapshot
            .execute(
                &format!(
                    "SELECT count(*),count(f_{integer}),count(f_{list}) FROM lake.raw.robot_{robot}"
                ),
                limits,
                &c,
            )
            .unwrap();
        assert_eq!(counts.rows[0], vec![json!("4"), json!("2"), json!("2")]);
        let nulls = snapshot
            .execute(
                &format!("SELECT count(*) FROM lake.raw.robot_{robot} WHERE f_{integer} IS NULL"),
                limits,
                &c,
            )
            .unwrap();
        assert_eq!(nulls.rows[0][0], "2");
        let filtered = snapshot.execute(&format!("SELECT f_{integer},row_number() OVER (ORDER BY _hs_source_sequence) FROM lake.raw.robot_{robot} WHERE f_{integer} IS NOT NULL"), limits, &c).unwrap();
        assert_eq!(filtered.rows.len(), 2);
        let direct = snapshot
            .observations(
                &robot,
                ObservationFilter {
                    field_id: Some(&list),
                    time_range: Some((7, 8)),
                    ..Default::default()
                },
                limits,
                &c,
            )
            .unwrap();
        assert_eq!(direct.rows.len(), 1);
        assert_eq!(direct.columns.len(), 15);
        let fields = library.discover("fields", Some(&robot), &c).unwrap();
        assert_eq!(fields.rows.len(), 2);
        {
            let conn = library.connect(false, &c).unwrap();
            conn.execute_batch(&format!(
                "DELETE FROM telemetry.robot_{robot} WHERE source_id='{source}'"
            ))
            .unwrap();
        }
        assert_eq!(
            snapshot
                .execute(
                    &format!("SELECT count(*) FROM lake.raw.robot_{robot}"),
                    limits,
                    &c
                )
                .unwrap()
                .rows[0][0],
            "4"
        );
        assert_eq!(
            library
                .query(
                    &format!("SELECT count(*) FROM lake.raw.robot_{robot}"),
                    limits,
                    &c
                )
                .unwrap()
                .rows[0][0],
            "0"
        );
    }
}

// A one-shot, library-scoped rendezvous. Compiled only into unit-test builds;
// no environment switches, process-global query behavior, or production delays.
#[cfg(all(test, feature = "desktop"))]
pub(crate) mod test_gate {
    use super::*;
    use std::sync::{Mutex, OnceLock, mpsc};
    type Entry = (mpsc::Sender<String>, mpsc::Receiver<()>);
    static GATES: OnceLock<Mutex<std::collections::HashMap<PathBuf, Entry>>> = OnceLock::new();
    pub struct Gate {
        pinned: mpsc::Receiver<String>,
        release: mpsc::Sender<()>,
    }
    impl Gate {
        pub fn install(root: &Path) -> Self {
            let (tx, pinned) = mpsc::channel();
            let (release, rx) = mpsc::channel();
            assert!(
                GATES
                    .get_or_init(Default::default)
                    .lock()
                    .unwrap()
                    .insert(root.to_owned(), (tx, rx))
                    .is_none()
            );
            Self { pinned, release }
        }
        pub fn pinned(&self) -> String {
            self.pinned
                .recv_timeout(Duration::from_secs(30))
                .expect("query did not pin")
        }
        pub fn release(&self) {
            let _ = self.release.send(());
        }
    }
    impl Drop for Gate {
        fn drop(&mut self) {
            self.release();
        }
    }
    pub fn pause(root: &Path, snapshot: &str, c: &Control) -> Result<()> {
        let entry = GATES
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .remove(root);
        if let Some((pinned, release)) = entry {
            pinned.send(snapshot.into()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                c.check()?;
                assert!(
                    Instant::now() < deadline,
                    "query test gate exceeded 30 seconds"
                );
                match release.recv_timeout(Duration::from_millis(10)) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        }
        c.check()
    }
}

#[cfg(test)]
#[test]
fn lifecycle_blocked_reader_cancels_and_releases_handles() {
    let directory = tempfile::tempdir().unwrap();
    let lib = Library::open(directory.path()).unwrap();
    let control = || Control::new(Duration::from_secs(30));
    let lock =
        locking::Lock::acquire(directory.path(), "lifecycle.lock", true, &control()).unwrap();
    let waiting = locking::test_wait::observe(directory.path());
    let c = control();
    let worker_control = c.clone();
    let (done, result) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        done.send(lib.query("SELECT 1", Limits::default(), &worker_control))
            .unwrap();
    });
    waiting.recv_timeout(Duration::from_secs(30)).unwrap();
    c.cancel();
    assert_eq!(
        result
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap_err()
            .code,
        "cancelled"
    );
    worker.join().unwrap();
    drop(lock);
    let _exclusive =
        locking::Lock::acquire(directory.path(), "lifecycle.lock", true, &control()).unwrap();
}
