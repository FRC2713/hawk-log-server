# Plan 1: stop ordinary queries from running out of memory

**Status, 2026-12-31:** the `records` rewrite, the error and the query guide text are on branch `fix/query-memory`. The scouting tables were built later with plan 5, on feat/match-analysis. `scouting_clock` also stores match_time_us, and `scouting_timing` also stores auto_end, match_end, the scheduled time and whether the video has cuts. `query_too_large` uses the default 400 status, so `src/main.rs` did not need a change.

Checked on 16M synthetic rows, half Hoot and half WPILog: every row was identical, filtered queries were as fast or faster, and queries that scan every row took about 20% longer.

There were two failures with two different causes. Neither is fixed by a bigger limit.

## 1. Problem and evidence

Tests used DuckDB 2.0.0 (the version the server pins) on a copy of the local library, which holds this exact source (47.4M rows locally, 50.4M live). I rebuilt three sources in the current `schema.sql` layout. DuckDB had 1 GiB, every process was in a 3 GiB Windows job.

### Case A: joining time ranges to `records` (transcript line 1428)

**Cause: DuckDB hashes every row of the recording, because `records` looks up signal names after reading the samples.**

- `records` joins samples to `fields` by `field_id` at the end. In my three-source copy DuckDB guessed the samples side was tiny (3,689 rows, actually 47.4M) and the names side larger (14,035), so it loads the samples into memory. One name flips the guess and is safe; two or more is not.
- The source filter does reach `hoot_doubles`. The name filter does not. That part of the suspicion was wrong.
- The time filter is where the join hurts. With literal bounds it is applied before the hash (17.6M rows). With a joined range it is applied after (all rows), and each row is also 3 to 5 times wider (192 bytes, against 56 on the same slice and 40 on the full source).

| Query on the real source, 20 names unless noted | Rows read | Peak process memory | Spill | Result |
|---|---|---|---|---|
| Failing query, 3 GiB spill cap | not reported | 1.1 GiB | 3.0 GiB | Same error as live |
| Failing query, one name | 47.5M | 0.24 GiB | 0 | 0.9 s |
| Literal teleop range | 47.5M | 1.1 GiB | 0.27 GiB | 4.2 s |
| Failing query with field IDs | 5.8M | 1.1 GiB | 0 | 1.0 s |
| Literal teleop range with field IDs | 5.8M | 0.17 GiB | 0 | 0.2 s |
| **Failing query, rewritten view** | 5.8M | **0.10 GiB** | **0** | **0.2 s** |

Ruled out: quantile and arg_max state (count only used 668 MiB of spill against 715 on a 5.4M-row slice, where no row even matched the ranges); sorting and windows (none in the plan before the failure); the `UNION ALL` itself (the rewritten view keeps it).

### Case B: scouting timer query (`unnest` with `meta_json` fields)

**Cause: `meta_json` is parsed again for every unnested row.** DuckDB moves the `json_extract(meta_json, ...)` calls above the `unnest`. Each match has 162 timer entries, so 7 matches means 1,134 parses of a 240 KB text in one batch, about 2.8 MiB each, about 3.1 GiB. The live limit is 3.0. With one match the value is a constant and is parsed once, which is why that worked.

I used synthetic JSON with the live match's sizes (frames 1.7 MB, meta 242 KB, 162 entries) and 25 exports, as live. I had the query's shape, not its exact SQL.

| Variant | Peak process memory |
|---|---|
| 1 match | 56 MiB |
| 2 matches | 935 MiB |
| 7 matches | Out of memory at the 1 GiB limit |
| 7 matches, without `scout_matches` | Out of memory (so its window is not the cause) |
| 7 matches, no `meta_json` fields | 114 MiB |
| 7 matches, no `unnest` | 135 MiB |
| 7 matches, extract first and unnest in a second CTE | 138 MiB |
| 2 matches, frames text cut to a quarter | 911 MiB (so its size is not the cause) |
| 2 matches, meta text cut to a quarter | 311 MiB |

### Effect on other people

Memory, spill space and two worker threads are shared by all queries, Quack and imports (`Store::initialize` in `src/core/store.rs`; `deploy/serve.env.example`: 3072 MiB, 8192 MiB, 2 threads, 4 read slots). Defaults without that file are 512 MiB each and 4 threads. In a test, a query that takes 0.8 s alone **failed with the same out-of-memory error** while the bad one ran. A light query went from 0.15 to 0.50 s. The bad query also holds one of four slots for up to 20 s.

### Would a larger limit help?

No. At about 330 bytes a row (measured at 5.4M rows, extrapolated), this source needs roughly 15 GiB and the largest one (76M rows) roughly 24. The server guide specifies an 8 GB host with a 6 GiB service cap. The 20 s limit would stop it anyway. Case B grows with each match added.

## 2. Recommended design

1. **Rewrite `records` so names are resolved inside each branch, before the sample scan.** Same rows and columns; no change for callers.
2. **Store the scouting timer and match clock facts as columns at import**, so nobody parses JSON for them.
3. **Return a clear error** when a query still runs out of memory.
4. **Two lines of guide text.**

Main alternative for 1: tell agents to use field IDs. It helps (5.8M rows read, not 47.5M) but the range join still reached 1.1 GiB, and it relies on every caller remembering. Keep it as advice only.

Also considered: per-query limits (DuckDB's limits apply to the whole database, so this needs a second engine instance); a period option in `build_query` (useful for convenience, not needed for memory); rejecting range joins (they are fine after change 1).

## 3. Exact changes

**`src/core/store/schema.sql`**: add this view and build `records` on it. Tested as written.

```sql
CREATE OR REPLACE VIEW telemetry.named_samples AS
SELECT f.name, f.declared_type, t.* FROM telemetry.samples t JOIN fields f ON t.field_id=f.field_id
UNION ALL BY NAME
SELECT f.name, f.declared_type, k.source_id, k.field_id, t.source_sequence, t.source_time_us, k.value_varchar
FROM telemetry.hoot_strings t
JOIN (telemetry.string_keys k JOIN fields f ON k.field_id=f.field_id) ON t.string_key=k.string_key
UNION ALL BY NAME
SELECT f.name, f.declared_type, k.source_id, k.field_id, d.source_sequence, d.source_time_us, d.value_double
FROM telemetry.hoot_doubles d
JOIN (telemetry.double_fields k JOIN fields f ON k.field_id=f.field_id) ON d.field_key=k.field_key;
```

`records` then selects from `named_samples t JOIN sources s ON t.source_id=s.source_id`. List columns in today's order. `periods` and `build_query` need no edits. `all_samples` stays for `alignment.rs` and `summaries.rs`.

**`src/core/store/scouting.sql`**
- `scouting_clock(sha256, analysis_frame INTEGER, shown_s INTEGER)`, from `$.overlay.timer_s`, with a `scout_clock` view that adds `match_key`.
- `scouting_timing(sha256, fps DOUBLE, fps_source VARCHAR, match_start INTEGER, teleop_start INTEGER)`, with a `scout_timing` view. Keep these out of `scout_matches`, which import also reads.

**`src/core/store/scouting.rs`**: fill both in `project`; add both to the delete list in `import_scout` and anywhere else exports are removed. Existing exports need one reprocess (`reprocess_scout`) or a fill at startup like `summaries::fill_missing`.

**`src/core/query.rs::execute`**: turn DuckDB's "Out of Memory Error" into code `query_too_large`: "This query needed more memory than the server allows. Filter by source_id and field_id, use a shorter time range, or try again if another query was running." Drop DuckDB's tuning tips, which callers cannot use. Add the code to the status mapping in `src/main.rs`.

**`src/mcp/query.md`**: "Filter by source_id and field_id. Give each time range as literal bounds."
**`src/mcp/scouting.md`** (another agent is editing this file): "Use scout_clock for the video timer. If you must unnest JSON, extract every JSON value in one CTE and unnest in the next."

### Safe shapes on today's server, before the fix

- Safe: literal time bounds with `field_id IN (...)`; one name per query.
- Risky: `records` joined to ranges with two or more names; a long range with two or more names, which spills even when it succeeds.
- Risky: `unnest` in the same SELECT as other `json_extract` calls, for more than one match.

## 4. Tests

- Two sources in one small library, with double, string and boolean signals: old and new definitions return identical `records` rows, including repeated names and a null offset.
- `EXPLAIN` of the failing shape: the signal name filter appears below the `hoot_doubles` join. This guards the cause without a large fixture.
- A 128 MiB / 64 MiB store with a few hundred thousand Hoot doubles: the range join over two names succeeds. Confirm it fails on the old view first.
- `periods` returns the same intervals on a WPILog fixture with driver station flags.
- Import a scouting fixture: `scout_clock` and `scout_timing` match the JSON, null timer values stay null, reprocessing does not duplicate rows.
- A forced out-of-memory returns `query_too_large`, and the next query on that connection works.

## 5. Size, risks, dependencies

- View rewrite: small. Error and guide: small. Scouting tables: small to medium.
- Risk: the view changes every `records` query. I measured Hoot doubles well, WPILog only with synthetic rows (no change, 84 against 82 MiB). Benchmark `build_query`, alignment and the web comparison query (`src/web/aligned_samples.sql`) first.
- Other very large queries can still fail, and can still take a neighbour down. The error text is the only protection there.
- Plan 5 needs match timing too, so agree on `scouting_timing` before building either. Plan 6 adds more rows to `hoot_doubles`, so do this one first.

## 6. Questions for the user

None block the fix. One choice: after the rewrite none of my test queries spilled, so the 8 GiB spill cap could be lowered to make a runaway query fail sooner. I would leave it until real use confirms that.

## What was and was not checked

- **Verified:** both causes, by changing one thing at a time; the same Case A error text at smaller limits; the rewritten view on the failing query. Results matched the old view except three of the 40 rows' `arg_max`/`arg_min` times, where two samples tie on value. On a 2.2M-row slice, row counts and checksums over all 26 columns were identical.
- **Inferred:** the 15 and 24 GiB totals; that the live build has the same view (it runs older code, which I could not inspect).
- **Not checked:** the full failure at the live 3 GiB / 8 GiB limits. A 22M-row source had passed 5.4 GiB and was still growing when my 110 s test limit stopped it. `periods` returned no rows on my data, so its equality is untested. No Rust was built or run. The exact SQL for Case B.
