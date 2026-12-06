//! `/mcp`: the shared library as a remote MCP server (Streamable HTTP, stateless,
//! JSON responses). Tools return the same envelope as `/v1` and the CLI, and the
//! guidance comes from the skill's own documents, so the two never drift.
use super::*;
use axum::body::Bytes;
use serde::de::DeserializeOwned;

const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];
const INSTRUCTIONS: &str = include_str!("../../skills/hawk-scope/mcp.md");
const GUIDES: &[(&str, &str, &str)] = &[
    (
        "query",
        "Relations, published examples, filled values, exact values and outcomes",
        include_str!("../../skills/hawk-scope/query-contract.md"),
    ),
    (
        "recipes",
        "Tested SQL for summaries, time above a threshold, value changes and values at a moment",
        include_str!("../../skills/hawk-scope/sql-recipes.md"),
    ),
    (
        "knowledge",
        "Searching, citing and saving sourced knowledge notes",
        include_str!("../../skills/hawk-scope/knowledge-contract.md"),
    ),
    (
        "history",
        "Inspecting earlier queries and explicit reruns",
        include_str!("../../skills/hawk-scope/history-contract.md"),
    ),
];
const CATALOGS: &[&str] = &[
    "robots",
    "sessions",
    "recordings",
    "sources",
    "fields",
    "signals",
    "signal_names",
    "alignments",
    "source_provenance",
];
/// Results go into the agent's context, so defaults are smaller than the CLI's.
const DEFAULT_ROWS: usize = 1000;
const MAX_ROWS: usize = 10_000;
const DEFAULT_BYTES: usize = 1 << 20;
const MAX_BYTES: usize = 4 << 20;

pub(super) async fn no_stream() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "POST")],
        "This server answers each POST with JSON and keeps no sessions",
    )
        .into_response()
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

pub(super) async fn handle(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let message: Value = match serde_json::from_slice(&body) {
        Ok(message) => message,
        Err(_) => {
            return Json(rpc_error(Value::Null, -32700, "Send one JSON-RPC message"))
                .into_response();
        }
    };
    if message.is_array() {
        return Json(rpc_error(
            Value::Null,
            -32600,
            "Send one message per request; batches aren't supported",
        ))
        .into_response();
    }
    let Some(id) = message.get("id").cloned() else {
        // Notifications and responses need no reply.
        return StatusCode::ACCEPTED.into_response();
    };
    let method = message["method"].as_str().unwrap_or_default();
    let params = message.get("params").cloned().unwrap_or(json!({}));
    let result = match method {
        "initialize" => Ok(initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools() })),
        "tools/call" => Ok(call(&state, &params).await),
        "resources/list" => Ok(
            json!({ "resources": GUIDES.iter().map(|(topic, description, _)| json!({
            "uri": format!("hawk-scope://guide/{topic}"),
            "name": topic,
            "description": description,
            "mimeType": "text/markdown",
        })).collect::<Vec<_>>() }),
        ),
        "resources/read" => {
            let uri = params["uri"].as_str().unwrap_or_default();
            match uri.strip_prefix("hawk-scope://guide/").and_then(guide) {
                Some(text) => {
                    Ok(json!({"contents":[{"uri":uri,"mimeType":"text/markdown","text":text}]}))
                }
                None => Err((-32002, "No guide has this address")),
            }
        }
        _ => Err((-32601, "Unknown method")),
    };
    Json(match result {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err((code, message)) => rpc_error(id, code, message),
    })
    .into_response()
}

fn initialize(params: &Value) -> Value {
    let requested = params["protocolVersion"].as_str().unwrap_or_default();
    let version = PROTOCOL_VERSIONS
        .iter()
        .find(|v| **v == requested)
        .unwrap_or(&PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {"listChanged": false}, "resources": {"listChanged": false}},
        "serverInfo": {"name": "hawk-scope", "title": "Hawk Scope", "version": env!("CARGO_PKG_VERSION")},
        "instructions": INSTRUCTIONS,
    })
}

fn guide(topic: &str) -> Option<&'static str> {
    GUIDES
        .iter()
        .find(|(t, ..)| *t == topic)
        .map(|(.., text)| *text)
}

fn string(description: &str) -> Value {
    json!({"type":"string","description":description})
}

fn tool(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    read_only: bool,
) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type":"object","properties":properties,"required":required,"additionalProperties":false},
        "annotations": {"readOnlyHint": read_only, "openWorldHint": false},
    })
}

fn tools() -> Vec<Value> {
    let robot = string("Robot ID from list_robots");
    vec![
        tool(
            "read_guide",
            "Read a guide before relying on results: query (relations, examples, filled values, outcomes), recipes (tested SQL), knowledge or history.",
            json!({"topic":{"type":"string","enum":GUIDES.iter().map(|(t, ..)| *t).collect::<Vec<_>>()}}),
            &["topic"],
            true,
        ),
        tool(
            "list_robots",
            "List robots with their IDs, names, seasons and teams.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "discover",
            "Start here for a robot: published relations, readable column names with sessions, sources and types, and ready-to-run example SQL for common tasks.",
            json!({"robot":robot}),
            &["robot"],
            true,
        ),
        tool(
            "find_fields",
            "Find a robot's columns from everyday words, such as 'shooter speed' or 'battery voltage'. Synonyms match (flywheel/shooter, gyro/heading). Inspect the candidates in discover before choosing one.",
            json!({"robot":robot,"text":string("Words describing the signal"),"limit":{"type":"integer","minimum":1,"maximum":100}}),
            &["robot", "text"],
            true,
        ),
        tool(
            "catalog",
            "List catalog entries of one kind, optionally for one robot.",
            json!({"kind":{"type":"string","enum":CATALOGS},"robot":robot}),
            &["kind"],
            true,
        ),
        tool(
            "schema",
            "One robot's raw relation, fields with types, and signal names.",
            json!({"robot":robot}),
            &["robot"],
            true,
        ),
        tool(
            "search_sessions",
            "Find sessions by label, event or match text, such as 'Q48' or 'practice'. Labels are not identities; use the returned keys.",
            json!({"text":string("Text to find"),"robot":robot}),
            &["text"],
            true,
        ),
        tool(
            "query",
            "Run one read-only SELECT or WITH against observations, epochs or signals relations from discover. Scope it with explicit robot, session and source predicates and name only the columns you need. Returns columns, rows, complete, run_id and snapshot_id.",
            json!({
                "sql": string("One SELECT or WITH statement"),
                "max_rows": {"type":"integer","minimum":1,"maximum":MAX_ROWS,"description":format!("Rows to return; default {DEFAULT_ROWS}")},
                "max_bytes": {"type":"integer","minimum":1,"maximum":MAX_BYTES,"description":format!("Result size limit; default {DEFAULT_BYTES}")},
                "timeout_seconds": {"type":"integer","minimum":1,"maximum":120},
                "name": string("A short name for this query in history"),
                "robot": string("Requested robot, kept in history; not a predicate"),
                "session": string("Requested session, kept in history; not a predicate"),
                "source": string("Requested source, kept in history; not a predicate"),
            }),
            &["sql"],
            false,
        ),
        tool(
            "history_search",
            "Find earlier queries by text, outcome or scope. Inspection never runs SQL.",
            json!({"text":string("Literal text"),"outcome":string("Outcome, such as complete"),"robot":robot,"session":string("Session ID"),"source":string("Source ID"),"before":string("Earlier than this history ID"),"limit":{"type":"integer","minimum":1,"maximum":100}}),
            &[],
            true,
        ),
        tool(
            "history_get",
            "Show one earlier query's SQL, limits, outcome and context without running it.",
            json!({"id":string("History ID")}),
            &["id"],
            true,
        ),
        tool(
            "history_rerun",
            "Run an earlier query's exact SQL and limits again, linked to it. Only when the user asks for a rerun.",
            json!({"id":string("History ID")}),
            &["id"],
            false,
        ),
        tool(
            "knowledge_search",
            "Search sourced knowledge notes for a robot or season before analysis.",
            json!({"text":string("Words to match"),"robot":robot,"season":{"type":"integer"},"limit":{"type":"integer","minimum":1,"maximum":100}}),
            &[],
            true,
        ),
        tool(
            "knowledge_get",
            "Read one knowledge note with its sources and revision.",
            json!({"id":string("Note ID")}),
            &["id"],
            true,
        ),
        tool(
            "knowledge_operation",
            "Check whether a knowledge save with this operation ID was committed.",
            json!({"operation_id":string("Operation ID")}),
            &["operation_id"],
            true,
        ),
        tool(
            "knowledge_save",
            "Create or update a knowledge note. Read the knowledge guide first for the request shape; reuse an operation ID only with identical input.",
            json!({"request":{"type":"object","description":"The save request from the knowledge guide"}}),
            &["request"],
            false,
        ),
    ]
}

fn parse<T: DeserializeOwned>(arguments: Value) -> Result<T> {
    serde_json::from_value(arguments).map_err(|e| Error::new("invalid_arguments", e))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Robot {
    robot: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Kind {
    kind: String,
    robot: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Id {
    id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Topic {
    topic: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    request: SaveRequest,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OperationId {
    operation_id: String,
}

/// Run a tool. Failures are tool results with `isError`, so the agent sees them.
async fn call(state: &Arc<AppState>, params: &Value) -> Value {
    let name = params["name"].as_str().unwrap_or_default().to_owned();
    let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
    let envelope = match run(state, &name, arguments).await {
        Ok(envelope) => envelope,
        Err(error) => json!({"api_version":1,"ok":false,"error":error}),
    };
    let text = match (&name[..], envelope["data"].as_str()) {
        ("read_guide", Some(text)) => text.to_owned(),
        _ => envelope.to_string(),
    };
    json!({
        "content": [{"type":"text","text":text}],
        "isError": envelope["ok"] != json!(true),
    })
}

async fn run(state: &Arc<AppState>, name: &str, arguments: Value) -> Result<Value> {
    let data = match name {
        "read_guide" => {
            let Topic { topic } = parse(arguments)?;
            let text = guide(&topic).ok_or_else(|| {
                Error::new(
                    "invalid_arguments",
                    "Choose query, recipes, knowledge or history",
                )
            })?;
            json!(text)
        }
        "list_robots" => {
            parse::<HashMap<String, Value>>(arguments)?
                .is_empty()
                .then_some(())
                .ok_or_else(|| Error::new("invalid_arguments", "list_robots takes no arguments"))?;
            blocking(state, QUERY_TIMEOUT, |l, c| l.discover("robots", None, c)).await?
        }
        "discover" => {
            let Robot { robot } = parse(arguments)?;
            blocking(state, QUERY_TIMEOUT, move |l, c| {
                l.readable_names(Some(&robot), c)
            })
            .await?
        }
        "find_fields" => {
            let q: FieldQuery = parse(arguments)?;
            blocking(state, QUERY_TIMEOUT, move |l, c| {
                l.find_fields(&q.robot, &q.text, q.limit.unwrap_or(20), c)
            })
            .await?
        }
        "catalog" => {
            let Kind { kind, robot } = parse(arguments)?;
            blocking(state, QUERY_TIMEOUT, move |l, c| {
                l.discover(&kind, robot.as_deref(), c)
            })
            .await?
        }
        "schema" => {
            let Robot { robot } = parse(arguments)?;
            blocking(state, QUERY_TIMEOUT, move |l, c| robot_schema(l, robot, c)).await?
        }
        "search_sessions" => {
            let q: SessionSearch = parse(arguments)?;
            blocking(state, QUERY_TIMEOUT, move |l, c| {
                l.search_sessions(&q.text, q.robot.as_deref(), c)
            })
            .await?
        }
        "query" => {
            let mut request: QueryRequest = parse(arguments)?;
            request.max_rows = Some(request.max_rows.unwrap_or(DEFAULT_ROWS).min(MAX_ROWS));
            request.max_bytes = Some(request.max_bytes.unwrap_or(DEFAULT_BYTES).min(MAX_BYTES));
            return execute(state, Execution::New(request)).await;
        }
        "history_search" => {
            let q: HistoryQuery = parse(arguments)?;
            blocking(state, QUERY_TIMEOUT, move |l, c| {
                l.history_search(&q.into(), c)
            })
            .await?
        }
        "history_get" => {
            let Id { id } = parse(arguments)?;
            blocking(state, QUERY_TIMEOUT, move |l, c| l.history_get(&id, c)).await?
        }
        "history_rerun" => {
            let Id { id } = parse(arguments)?;
            return execute(state, Execution::Rerun(id)).await;
        }
        "knowledge_search" => {
            let q: KnowledgeQuery = parse(arguments)?;
            blocking(state, QUERY_TIMEOUT, move |l, c| {
                l.knowledge_search(
                    &q.text,
                    q.robot.as_deref(),
                    q.season,
                    q.all,
                    q.limit.unwrap_or(20),
                    c,
                )
            })
            .await?
        }
        "knowledge_get" => {
            let Id { id } = parse(arguments)?;
            blocking(state, QUERY_TIMEOUT, move |l, c| l.knowledge_get(&id, c)).await?
        }
        "knowledge_operation" => {
            let OperationId { operation_id } = parse(arguments)?;
            blocking(state, QUERY_TIMEOUT, move |l, c| {
                l.knowledge_operation(&operation_id, c)
            })
            .await?
        }
        "knowledge_save" => {
            let Save { request } = parse(arguments)?;
            blocking(state, QUERY_TIMEOUT, move |l, c| {
                l.knowledge_save(&request, c)
            })
            .await?
        }
        _ => {
            return Err(Error::new(
                "invalid_arguments",
                "Unknown tool; list the tools again",
            ));
        }
    };
    Ok(json!({"api_version":1,"ok":true,"data":data}))
}
