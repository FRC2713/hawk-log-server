# Plan 2: Remove dead ends from the MCP tools

**Status: built on feat/match-analysis.** Changes from the plan:

- `find_fields` keeps an optional search of all of a robot's logs. Each signal then comes from its newest log.
- The default limit stays 20. With 40, eight ordinary searches returned twice the text and no better first result.
- The unit SQL below fails on metadata that is not JSON, which some fields have. The view checks `json_valid` first.

## 1. Problem

Verified on the live server on 2026-12-31 unless marked otherwise.

**Field search does not lead to the next step.**
- `find_fields("turret")` returns 20 rows with only name, type, file count and session count. 17 of the 20 are tuning constants. `/Turret/Position` and the setpoints are cut off by the default limit, yet the reply says `complete: true`.
- `build_query` needs field IDs, and `find_fields` does not return them. Passing a name to `build_query` gives "Field not found. Refresh the library and choose the fields again."
- The other ways to list fields are too big. `catalog(kind=fields, robot)` returned 441,698 characters: 1,000 of 65,555 fields, sorted by random ID.

**Matches with a robot fails with a misleading message.** `catalog(kind=matches, robot=...)` and the invalid kind `match` both return "Choose a catalog from the tool list." The working copy has the same code. Its new tool description says matches takes no robot, but the error does not.

**Function errors look like permission errors.** `approx_quantile` and `base64` return `read_only_violation: Function X is outside the supported analytical capabilities`. That gives neither the allowed functions nor an alternative. Also:
- `->>` is refused although its equivalent `json_extract_string` is allowed. `->` reports "LAMBDA is not supported". `DESCRIBE` reports "SHOW_REF is not supported".
- `SELECT * FROM sources` fails with "Cast this output to a supported scalar or list type", without naming the column. The cause is the timestamp column `decoded_at`.
- Every SQL compile error ends with "Check the table and column names in the current catalog", even when the names are right, as in the ambiguous `session_id` error.

**Wrong IDs look like missing data.** `discover("2713")` and `find_fields(robot="nope")` succeed with no rows.

**Small SQL traps.**
- The chat joined `sessions` in 9 distinct queries, each time selecting `x.session`. `sources` and `records` already have `session`, but the query guide leaves it out of both column lists. That join caused the ambiguous `session_id` failure.
- `match_type` is 0 none, 1 practice, 2 qualification, 3 elimination. All 50 WPILogs agree with their filenames, apart from one P4 file recorded as type 0 and one `p0` file recorded as type 2. It is null for all 48 Hoot logs.
- `match_number` is also null for Hoot logs, so filtering on it silently drops them. `search_sessions("MAREA E15")` lists each of its three sessions twice, once with 15 and once with null.
- Units exist in `fields.metadata`, as `unit` in WPILogs and `units` in Hoot logs. The guide does not say so. About 92% of WPILog fields state no unit.

**Why the chat skipped these tools (inference; the transcript does not say).**
- `find_fields`: its description promises names only, and the chat needed IDs and ranges. Its two field dumps selected exactly those.
- `build_query`: it needs IDs first, returns SQL that needs another call, and gives a 100-row preview with no time bounds.
- `discover`: `search_sessions` had already returned the sessions. `discover` omits match type and start and end times, which the chat then queried by SQL. It returns all 70 recordings (at least 26,000 characters) when one session has three.

## 2. Recommended changes, in priority order

### A. Make `find_fields` return usable fields
Replace `robot` with `session_id`. Return one row per field in that session:

`field_id, source_id, source_label, name, declared_type, unit, sample_count, min_value, max_value, mean_value, matches`

- `matches` is the total before the limit, so a cut list is visible.
- Sort by literal match first (as now), then fields whose value changed, then non-numeric fields with several samples, then constants, then name.
- Default limit 40, maximum 100. I estimate about 220 characters a row, so 9,000 to 22,000 characters. The smallest result the chat's client moved to a file was 34,529.

I ran an equivalent query on session E15 (3). For "turret", 41 fields matched and the 16 that changed came first, including position, setpoints and currents. For "fault", 1,019 matched but only 68 changed, and `device_52_fault_boot_during_enable` came 59th. That is the fault the chat missed. It is past the default limit of 40, so finding it takes `limit: 100` or a narrower search such as "device_52 fault".

*Alternative:* keep the robot-wide search and add an optional session. Rejected because it needs two result shapes. To compare one signal across matches, query `signal_summaries` by name.

"turret" still will not find `device_52`. That needs saved robot knowledge, which is another plan.

### B. Accept a robot for matches
Filter to matches where `scout_teams.team` equals the robot's team. Checked live: 16 matches for 2713 and 9 for 148. If the robot has no team number, return: "This robot has no team number. Call catalog with kind matches and no robot."

Matches with video but no export have no team list, so they appear only without a robot. The tool description must say so.

*Alternative:* a specific error. Rejected because the request is reasonable and the filter is small.

### C. Fix function errors and widen the allowlist slightly
Use code `unsupported_function` and this message: "approx_top_k isn't available. Allowed functions: ...", followed by the whole list (about 1,700 characters, only on failure).

Add these functions. I confirmed each named function is in the bundled DuckDB 1.20000.1 source, but did not run them.

| Add | Why it is safe and useful |
|---|---|
| `approx_quantile` | Pure aggregate using a T-Digest summary. It should need far less memory than `quantile_cont`, which keeps every value. Results are approximate. |
| `base64`, `min_by`, `max_by`, `mod`, `len` | Other names for functions or operators already allowed. |
| `->>` | Same result as `json_extract_string`. |
| `count_if`, `regr_slope`, `regr_intercept`, `regr_r2` | Pure aggregates with small fixed state. Useful for fault counts and trends. The chat did not try them, so drop them if you want only proven needs. |

Leave out `printf`, `format`, `repeat` and `lpad` (output size is set by an argument), `list_aggregate` (calls other functions by name) and lambdas (no evidence of need).

*Alternatives:* suggesting the nearest name is unreliable, because similar spelling does not mean similar purpose. Listing every function in the guide costs tokens on every read.

### D. Correct the query guide
- Add `session`, `team` and `season` to the `sources` columns, and `session`, `session_id`, `robot_id` and `filename` to `records`. Say: "Both already include the session name. Join `sessions` only for notes."
- Add the `match_type` values. Say that Hoot logs have null `match_type` and `match_number`, so filter by `session_id` to get every recording.
- Say that `unit` is null when the log does not state one.
- Say that `information_schema.columns` lists columns. This works today.

*Alternative:* return `match_type` as text from the `sources` view. Two Rust queries read the integer, so one guide line is cheaper.

### E. Fix the remaining misleading replies
- Unknown robot: `not_found`, "No robot has ID '2713'. Use robot_id from list_robots."
- Unknown field in `build_query`: "No field has ID '/Turret/Position'. Use field_id from find_fields."
- Unsupported result type: name the column and its type.
- `DESCRIBE`: point to `information_schema.columns`. `->`: point to `json_extract`.
- Remove the generic line after SQL compile errors. DuckDB already suggests close names.
- `search_sessions`: one row per session.

### F. Make `discover` and `catalog` distinct
- `discover` takes `session_id` and returns that session's recordings, adding `match_type`, `start_us` and `end_us`.
- `catalog(kind=sources, robot)` stays as the robot-wide list. It returns the same rows as `discover` today.
- Remove `catalog(kind=fields)`. A replaces it.

## 3. Changes by file

- **src/core/store/schema.sql**
  - `signal_summaries`: add `unit` as `coalesce(json_extract_string(f.metadata,'$.unit'), nullif(json_extract_string(f.metadata,'$.units'),''))`.
  - `sources`: cast `decoded_at` to VARCHAR.
- **src/mcp.rs** (another agent is editing this file)
  - `field_query`: read `signal_summaries` for one session. All 81,590 declared fields in the live library have a summary, so nothing is lost.
  - `Tool::FindFields` and `Tool::Discover`: take `session_id`. Return `not_found` for an unknown session.
  - `Tool::Catalog`: make `kind` an enum so bad values list the valid ones. The fallback error in `catalog_query` goes away.
  - `match_catalog`: take `Option<String>` for the robot, filter the SQL, and skip the step that appends video-only matches when a robot is given.
  - Add one robot check for `catalog`, `search_sessions` and `knowledge_search`.
  - `SearchSessions`: group by session, use `max(match_number)`, and test the text with `HAVING bool_or(contains(...))`. I ran this form live and got one row per session.
  - Update the tool descriptions and server instructions. The flow becomes `search_sessions`, `discover`, `find_fields`, `build_query`.
- **src/core/query.rs**: `FUNCTIONS`, `SYNTAX` (`->>`), the function branch and messages in `node`, and two error messages in `execute`. Keep `read_only_violation` for writes and commands.
- **src/core/store/projection.rs**: the not-found message. Change `BuiltQuery.columns` from names to `{name, declared_type, unit}` so units arrive with the query.
- **Guides**: `query.md` and `recipes.md` as above. `scouting.md` and `SKILL.md` say "no robot" for matches (both being edited by the other agent).
- **evals/run_evals.py** and **README.md**: update calls and descriptions for the new arguments and columns.

## 4. Tests

- `find_fields`: a fixture with one changing field, one constant and one string, all matching. Assert order, `field_id`, `unit` from both metadata forms, and `matches` greater than the row count at `limit: 1`. Pass the returned ID to `build_query` and run the SQL.
- Matches: two exports with different teams plus one video-only match. With a robot, only its team's match. Without, all three. A robot with no team gives the specific error.
- Allowlist: each added function validates and runs on a tiny input. `getenv` still fails, with code `unsupported_function` and a message that includes `quantile_cont`. Existing rejection cases still fail.
- `SELECT * FROM sources` succeeds. A struct result names its column.
- A WPILog and a Hoot log in one session give one `search_sessions` row.
- An unknown robot, session and field each return `not_found` containing the ID sent.
- An invalid catalog kind lists the valid kinds.

## 5. Size, risks and dependencies

| Item | Size |
|---|---|
| A | Medium |
| B, C, D, E, F | Small each |

- A, B, E and F edit `src/mcp.rs`. Start after the contact sheet work lands.
- Sorting constants last can hide a setting someone is looking for. `matches` shows that more exist, and a narrower search finds it.
- The allowlist also governs remote DuckDB access through `src/core/store/quack.rs`, so additions apply there too.
- Left to the memory plan: the out-of-memory message suggests changing a setting that clients cannot change, and `build_query` has no time bounds.
- Left to the contact sheet agent: `video_not_available` tells an MCP client to use a button in the web page.

I did not compile anything or measure `approx_quantile` memory. The live server is an older build, so I checked the working copy by reading it.

## 6. Question for the user

Do you ever need to search field names across all of a robot's logs at once, without choosing a session? If so, keep an optional robot-wide mode in A.
