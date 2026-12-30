# Scoped signal queries on the native server

December 17, 2026

**Keep `records` as the default.** For one field, query its observed samples directly. For two or more, let the user choose the timestamps they care about and generate a short `WITH` clause for those fields and files. Give MCP clients the same recipe. Leave the final `SELECT` editable so people can plot, aggregate or join to `periods` without learning a new query language.

I would start with a worked MCP recipe and an editor action that inserts the SQL for the selected fields. An agent can write the recipe today. A shared generator is worthwhile for choosing typed value columns, quoting names, checking repeated declarations and handling time boundaries consistently. A template and an agent producing identical SQL have the same database cost. These tests measure SQL and API behavior, not model accuracy, token cost or time spent on discovery.

## Results

On the [three TXCMP2 logs](wpilogdb-comparison.md), compute mean and peak instantaneous battery power per file, weighting each distinct current timestamp equally. Pair with the latest voltage at or before that timestamp in the same file. Both fields are doubles. Keep unmatched current ticks and report coverage. This is a sample mean, not a time average or energy estimate.

| Approach | Q42 only, direct | All three, direct | All three, MCP | SQL bytes, three | Peak MiB, three direct |
|---|---:|---:|---:|---:|---:|
| Prebuilt 574-field view | 142.9 ms | 230.6 ms | 386.9 ms | 592 | 127.5 |
| Generated two-field CTE with both origin times | 11.6 ms | 18.9 ms | 29.1 ms | 1,717 | 86.3 |
| CTE carrying only voltage | 12.3 ms | 20.7 ms | 30.5 ms | 1,026 | 85.3 |
| Two series from `records` with `ASOF LEFT JOIN` | 18.4 ms | 32.2 ms | 40.6 ms | 1,026 | 94.5 |
| ASOF with pre-resolved IDs on `telemetry.samples` | 7.4 ms | 36.8 ms | 37.1 ms | 1,164 | 95.8 |
| [Table macro](../scripts/paired_doubles.sql) carrying only voltage | 9.8 ms | 22.7 ms | Rejected | 468 | 85.5 |

Both direct columns use the same three-file database. All six shapes matched an independent event walk on **15,916 timestamps** including both values and voltage origin time. All ticks had a voltage on these logs. The first five shapes also returned matching summaries through HTTP and MCP. Small timing differences among narrow queries are inconclusive.

- **View cost.** This is a simplified reconstruction of the [desktop projection](../src/core/publication.rs) on native `records`, without aliases or mapping history. It groups every timestamp, then carries values and their origin times. Only two signals were requested. Creating the 574-field views took 263 ms, excluded from the table. Separate median `PREPARE` times were 193 ms for the wide view and 4.5 ms for the generated CTE. On Q42 alone, increasing the view from 10 to 558 fields increased preparation from 5.6 to 125.7 ms. Even a 10-field view over all three logs took 74.5 ms to query because the timeline still includes unrelated updates.
- **Semantics.** On Q42, averaging every row of the carried view gives 4.246 W across 1,537 timestamps. Sampling at the 1,352 current timestamps gives 4.231 W. A change in what else gets logged can change the first number. Use a union of selected update times for a state plot, a specific field's timestamps for sample statistics, and duration weighting for a time average.
- **Helpers.** The compact CTE and the more general generated projection were close. The latter is useful for many companion fields. An ASOF join expresses the sampling rule clearly for a pair. Resolving IDs and using the underlying table did not consistently help, even excluding catalog lookup. Prefer the public schema. A table macro gives the shortest call, but even when installed on a disposable database it was rejected by the [analytical function allowlist](../src/core/query.rs). No server permissions changed.

## A recipe for an agent or SQL editor

> Use `list_robots`, `discover` and `find_fields` to choose files and fields. Check `fields` for one matching declaration and the expected type in each file. If a name is reused, resolve specific field IDs before pairing. State which field sets the timestamps. Break ties by last source sequence. Keep unpaired rows, report coverage and inspect the age of carried values. Check `complete` and `limit_reason` before summarizing.

Substitute the chosen source ID for `SOURCE`. Everything through `readings` can be generated. For example, to inspect voltage age, replace the last SELECT with `SELECT t, t - voltage_t AS age_us FROM readings ORDER BY t LIMIT 50`.

```sql
WITH ticks AS (
  SELECT source_id, source_time_us AS t,
         arg_max(value_double, CASE WHEN name='/SystemStats/BatteryCurrent' THEN source_sequence END) AS x,
         arg_max(value_double, CASE WHEN name='/SystemStats/BatteryVoltage' THEN source_sequence END) AS y
  FROM records
  WHERE source_id IN ('SOURCE')
    AND name IN ('/SystemStats/BatteryCurrent', '/SystemStats/BatteryVoltage') AND declared_type='double'
  GROUP BY source_id, source_time_us
), readings AS (
  SELECT source_id, t, x AS amps,
         last_value(y IGNORE NULLS) OVER w AS volts,
         last_value(CASE WHEN y IS NOT NULL THEN t END IGNORE NULLS) OVER w AS voltage_t
  FROM ticks
  WINDOW w AS (PARTITION BY source_id ORDER BY t)
  QUALIFY x IS NOT NULL
)
SELECT source_id, count(*) AS ticks, count(volts) AS paired,
       avg(amps * volts) AS mean_watts, max(amps * volts) AS peak_watts
FROM readings GROUP BY source_id ORDER BY source_id
```

`QUALIFY` runs after the window so voltage-only updates survive long enough to be used. This example allows unlimited carry within a file. If freshness matters, set a maximum age explicitly. For an interval, keep the last voltage before the start or filter the output after pairing. For different clocks use aligned `session_time_us` only within one session with valid offsets and explicit source pairs. These tests pair fields inside each file.

## Measurement record

[Benchmark script](../scripts/compare_signal_queries.py), Windows x64, DuckDB Python 2.0.0. The server was the local native release from the working tree based on `e503db23f1a274eb8053fcf7d6d0af324db5ca6a`, SHA-256 `FFEE1E0DF0777A6D1C29DCBC0B41760EE66B4949BDE3ED60FE1C1A9C036F25B3`. The three copied logs were imported sequentially under one robot into a disposable library, totaling 2,179,191 observations. One Windows Job Object at a time capped committed memory at 1,536 MiB. Four DuckDB threads, 512 MiB engine limit, temporary spill directories limited to 256 MiB direct and 512 MiB server. Peak process commit includes verification. Each latency is the median of seven runs after one warm-up. Direct times include planning, execution and fetching the summary. MCP includes local HTTP, validation and JSON, rotating the five cases on a persistent connection.

The following are the local harness commands from `target/wpilib-comparison`. The job wrapper and local copies are test equipment. To reproduce the SQL elsewhere, run the inner Python command under an OS memory cap against a closed disposable copy. Use the copy's own source IDs. Start with one log and width 10 and check process memory before each increase.

```text
python run.py scopes-import<N> python prepare_scopes.py <zero-based file index>
python run.py <label> python ../../scripts/compare_signal_queries.py compare-scopes/scope.duckdb <case> --width <width> --sql <label>.sql [--bias] [--source d9613823015c17cf04681a1a6796e633]
python run.py scopes-api python api_scopes.py
python run.py scopes-api-macro python api_macro.py
python run.py scopes-edges python check_scope_edges.py
python run.py scopes-edges2 python check_scope_edges.py two
```

- All 3 imports and 29 direct cases passed. Prefixes `s1`, `s2`, `s3` mean the first one, two or three of Q42, Q72, Q67. `q42` applies the source argument to the three-file database. Each prefix ran `cte` (scoped), `asof` and `ids` at width 2. Prefixes `s3` and `q42` also ran `anchor` and `macro` at width 2. The wide suffix `w<width>` used 10/20/40/80/160/320/558 for s1, 10/558 for s2, 10/558/574 for s3 and 574 for q42. Only s1w10, s2w558, s3w558 and s3w574 used `--bias`.
- Script SHA-256 prefixes were `C6CF6A1CF03441E7` for the first 25 cases, `BDF9DB37C8CE9E9F` after adding the two anchor cases and `5B8B8F74DDCFFF38` after adding the two macro cases. Each addition left existing query shapes unchanged. Macro SQL SHA-256 prefix was `4DE4363B93F31C21`.
- The first API run installed ordinary views on a temporary copy. All 3 discovery checks, 40 MCP summaries and 5 HTTP summaries passed. The separate macro run stopped at its first macro call with `read_only_violation`. No macro latency was recorded. The small fixture runs passed 4 and 8 comparisons respectively across scoped, anchor, ASOF and macro SQL, including duplicate timestamps, out-of-order input, missing predecessors, unrelated updates, zero values and separate sources.
