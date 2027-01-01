use super::*;
use base64::Engine;
use duckdb::{Connection, types::Value};
use serde_json::{Value as Json, json};
use std::sync::Mutex;
pub const MAX_SQL_BYTES: usize = 1024 * 1024;
const MAX_ROWS: usize = 1000;
const MAX_BYTES: usize = 4 * 1024 * 1024;
#[derive(Debug, Clone, Serialize)]
pub struct Column {
    pub name: String,
    pub logical_type: String,
    pub encoding: &'static str,
}
#[derive(Debug, Clone, Serialize)]
pub struct QueryResult {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Json>>,
    pub complete: bool,
    pub snapshot_id: String,
    pub run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_reason: Option<Json>,
}

/// Closed capability list: no extension mutation helpers or dynamic SQL evaluators.
const FUNCTIONS: &str = "count count_if sum avg min max first last any_value arg_min arg_max min_by max_by median quantile quantile_cont quantile_disc approx_quantile stddev stddev_pop stddev_samp variance var_pop var_samp corr covar_pop covar_samp regr_slope regr_intercept regr_r2 bool_and bool_or bit_and bit_or string_agg list array_agg row_number rank dense_rank percent_rank cume_dist ntile lag lead first_value last_value nth_value abs sign mod round floor ceil ceiling trunc sqrt cbrt pow power exp ln log log10 sin cos tan asin acos atan atan2 pi degrees radians greatest least coalesce ifnull nullif if concat concat_ws lower upper length len char_length octet_length substring substr left right trim ltrim rtrim replace starts_with ends_with contains split_part string_split regexp_matches regexp_replace regexp_extract list_value list_extract list_length array_length list_sum list_avg list_min list_max list_sort list_reverse list_distinct list_contains list_concat list_slice list_position list_append list_prepend array_to_string range generate_series unnest encode decode hex unhex base64 to_base64 from_base64 typeof isfinite isinf isnan json_extract json_extract_string json_keys json_array_length json_type";
/// Names DuckDB's parser gives to operators and SQL syntax such as `LIKE`, `EXTRACT` and `INTERVAL`.
const SYNTAX: &str = "+ - * / // % ^ ** || & | << >> ~ @ ^@ ~~ !~~ ~~* !~~* ~~~ ->> like_escape not_like_escape ilike_escape not_ilike_escape regexp_full_match count_star date_part overlay position row map struct_pack struct_extract to_years to_months to_days to_hours to_minutes to_seconds to_milliseconds to_microseconds to_weeks to_quarters";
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
                if let Some(top) = stack.last_mut().filter(|f| f.object)
                    && top.key.take().as_deref() == Some("type")
                {
                    return Err(malformed());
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
        return Err(match name {
            "SHOW_REF" => Error::new(
                "invalid_sql",
                "DESCRIBE and SHOW aren't available. List columns with SELECT column_name, data_type FROM information_schema.columns WHERE table_name='records'.",
            ),
            "LAMBDA" => Error::new(
                "invalid_sql",
                "Lambdas and the -> operator aren't available. For JSON, use ->> or json_extract.",
            ),
            _ => violation(format!("{name} is not supported in analytical queries")),
        });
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
        if !(listed(FUNCTIONS, &name) || listed(SYNTAX, &name) || listed(extra, &name)) {
            return Err(Error::new(
                "unsupported_function",
                format!("{name} isn't available. Allowed functions: {FUNCTIONS}"),
            ));
        }
        if !unqualified() {
            return Err(violation(format!("Call {name} without a schema name")));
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
                "Cast this output to VARCHAR, a number or a list",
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

pub(crate) fn execute(
    conn: &Connection,
    snapshot_id: &str,
    sql: &str,
    c: &Control,
    run_id: String,
) -> Result<QueryResult> {
    validate(sql)?;
    c.check()?;
    let watchdog = InterruptGuard::start(conn, c)?;
    let result = (|| -> Result<QueryResult> {
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| Error::new("invalid_sql", e))?;
        // duckdb-rs 1.20000.1: stream_arrow executes the statement with
        // duckdb_execute_prepared_streaming. Dropping its unconsumed handle
        // leaves the result on Statement; raw_query only creates Rows over
        // that result, without execution or Arrow column-name rewriting.
        stmt.stream_arrow([]).map(drop)?;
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
            json!({"kind":"rows","limit":MAX_ROWS}),
            json!({"kind":"bytes","limit":MAX_BYTES}),
        ] {
            output.limit_reason = Some(reason);
            size = size.max(serialized_size(&output)?);
        }
        output.complete = true;
        output.limit_reason = None;
        if size > MAX_BYTES {
            return Err(Error::new(
                "result_limit",
                "Query result metadata exceeds byte limit",
            ));
        }
        while let Some(row) = cursor.next()? {
            c.check()?;
            if output.rows.len() == MAX_ROWS {
                output.limit_reason = Some(json!({"kind":"rows","limit":MAX_ROWS}));
                break;
            }
            let values = (0..output.columns.len())
                .map(|i| {
                    encode(row.get::<_, Value>(i)?).map_err(|mut e| {
                        let column = &output.columns[i];
                        e.message =
                            format!("{} is {}. {}.", column.name, column.logical_type, e.message);
                        e
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            let bytes = serde_json::to_vec(&values)
                .map_err(|e| Error::new("serialization", e))?
                .len()
                + usize::from(!output.rows.is_empty());
            if size + bytes > MAX_BYTES {
                output.limit_reason = Some(json!({"kind":"bytes","limit":MAX_BYTES}));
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
        // DuckDB suggests server settings that a caller cannot change.
        if e.message.contains("Out of Memory Error") {
            e = Error::new(
                "query_too_large",
                "This query needed more memory than the server allows. Filter by source_id and field_id, use a shorter time range, or try again if another query was running.",
            );
        }
        e.details = Some(json!({"run_id":run_id,"snapshot_id":snapshot_id}));
        e
    })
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
            "SELECT approx_quantile(x,0.95), min_by(x,t), max_by(x,t), count_if(x>1), regr_slope(x,t), regr_intercept(x,t), regr_r2(x,t) FROM s",
            "SELECT mod(a,2), len(b), base64(c), j->>'$.a' FROM t",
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
        let blocked = validate("SELECT getenv('PATH')").unwrap_err();
        assert_eq!(blocked.code, "unsupported_function");
        assert!(blocked.message.starts_with("getenv isn't available."));
        assert!(blocked.message.contains("quantile_cont"));
        let describe = validate("DESCRIBE sources").unwrap_err();
        assert!(describe.message.contains("information_schema.columns"));
        let arrow = validate("SELECT j->'$.a' FROM t").unwrap_err();
        assert!(arrow.message.contains("json_extract"));
        assert_eq!(validate("SELEC 1").unwrap_err().code, "invalid_sql");
        assert_eq!(
            validate(&"x".repeat(MAX_SQL_BYTES + 1)).unwrap_err().code,
            "invalid_sql"
        );
    }
}
