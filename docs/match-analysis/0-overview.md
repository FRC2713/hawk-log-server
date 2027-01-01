# Overview: better match analysis

**Goal:** make the log server better at match analysis for next season. The 2026 matches in these plans are test data.

Eight plans, checked against each other. Where this page and a plan disagree, this page wins.
**Status:** steps 1 to 4 are built on the local branch `feat/match-analysis` and measured in [results.md](results.md). Nothing is merged or deployed, and the live server runs an older build. Each plan starts with what was built differently. The sections below are the plan as it was agreed.

**Still open**
- The contact sheet work was not committed, so it is not connected. When it lands, `get_match_contact_sheet` should accept `source_id` with log times as `get_match_frames` does (`frames.rs` does the conversion), and its matches catalog change should keep the robot filter.
- After a deploy, the first start fills in links, timers and devices for the whole library. Reprocess WPILogs once to get struct values as signals.
- The evals runner has no `--url` or `--questions` option. The real-match runs in results.md used a separate script.

## Order

**Step 0. Let the contact sheet work land.** It is editing README.md, SKILL.md, docs/match-video-plan.md, src/frames*, src/main.rs, src/mcp.rs, src/mcp/scouting.md and src/mcp/tests.rs. The `records` rewrite in step 1 touches none of these and can start now.

**Step 1. Stop the failures (small)**
1. Rewrite the `records` view so names are resolved before samples are read (plan 1). **On branch `fix/query-memory`.**
2. Clear out-of-memory error (plan 1). **On the same branch.** It did not need src/main.rs.
3. `matches` accepts a robot; blocked-function errors list what is allowed; query guide fixes (plan 2, items B to F).
4. Match review guide, plus the position-decoding expression as a recipe (plan 4; plan 6, step 1).

**Step 2. Join logs and video (medium)**
5. Timer and timing tables at import (plans 1 and 5).
6. Match links, log time in the frame tools, "Matches to check" panel (plan 5).
7. Better `find_fields` (plan 2, item A).

**Step 3. Point at problems (medium)**
8. Device problem summary (plan 3).
9. Device names from the logs, then robot notes (plan 7).
10. `compare_recording` (plan 8). Test it on other known failures first: its scoring was chosen after seeing E15.

**Step 4. Readable positions at import (medium)**
11. Plan 6, step 2. Least urgent, because the recipe in step 1 already works.

Shorten the match guide as steps 2 to 4 land.

## Conflicts settled

| Conflict | Decision |
|---|---|
| Plan 5 `scouting_timer`, plan 1 `scouting_clock` and `scouting_timing` | One `scouting_clock(sha256, analysis_frame, shown_s)` and one `scouting_timing`, as in plan 1. Plan 5 reads both. |
| Plans 3 and 7 both create src/core/store/devices.rs | `device_problems.rs` (plan 3) and `device_names.rs` (plan 7). |
| Plans 2, 3, 4 and 8 all edit the server instructions, and two say "call this first" | Use plan 4's text: one pointer to the match guide. The guide sets the order. |
| Plans 1 and 6 both change how `records` reads doubles | Plan 1 first. Plan 6 then renames the table inside plan 1's view. |
| Plans 2 and 7 both change `find_fields` | Plan 2 first. Plan 7 adds device names to the new output. |
| Plans 5 and 8 both work out a log's real-world start time | Store it once as plan 8's `recorded_us`; plan 5 uses it. |
| Plans 1, 3, 5 and 7 all fill in existing logs at startup | One fill routine, one log at a time. Measure one large log under a memory cap before running the library. |

Plan 4's SQL ran without errors on the live server, but recheck it against plan 1's safe shapes before publishing, because plan 1 finished later.

## Decisions for the user

| Question | Default if unanswered | Needed for |
|---|---|---|
| Is bridge brownout routine for this robot? | Group as routine | Step 3 |
| Search fields across all of a robot's logs? | One session, with an all-logs option | Step 2 |
| Earlier-match comparison: same event or whole season? | Same event | Step 3 |
| Include robot notes in cloud upload? | No | Step 3 |
| Up to 1.4 GB more disk before compression, and one reprocess of 50 WPILogs? | Trial on a copy first | Step 4 |

Settled by the user on 2026-12-31: sync uses real shared values, mainly the match timer, with major mismatches flagged in the library. E15 auto ended with an A-Stop. Team 148 Qual 42 can be the second test match.

The user also approved about 18 test runs of the match guide on their Claude account. Model not chosen. Run them against a copy of the library.

**Turn motors, checked in E15 (3):** devices 11, 14, 17 and 20 are modules 0 to 3. Over the first 30 s of teleop, turn velocity correlated 0.59 to 0.66 for the right pairs and at most 0.40 for the others. Turn current gave the same matches, more weakly.

## Test cases for step 3: intake roller motors 42 and 43

The user did not know about these. Times are session seconds, from supply_voltage gaps over 0.25 s.

| Match | Expected result |
|---|---|
| Q21 | 42 cuts out about 80 times from 242.7, 14 s into teleop. 43 is steady. |
| Q27 | 42 silent 1.0 s in auto (100.6). |
| Q33 | 43 silent 1.0 s in teleop (411.0). |
| Q48 | 42 and 43 stop for good at 135.5, 9 s into teleop. The CANdle on the same bus continues to 315. |
| E3 | 43 silent five times, 0.4 to 1.7 s, all during the match. |
| E11 | 43 silent 401.6 to 407.1 and 418.1 to 498.1, then never seen again. 42 is steady. |

Must not be blamed on these motors: gaps shared by both, in Q21 (354.4), Q27 (264.4), Q33 (220.9) and Q48 (108.3). In Q21 and Q48 the CANdle's sample count is short by the same amount, so the whole bus stopped logging.

## Main unknowns

- No Rust was built for plans 2 to 8.
- The `records` rewrite was tested on a local copy at smaller limits, not at the live 3 GiB / 8 GiB limits. `periods` had no rows to compare.
- Videos with cuts or without a timer are untested; there are no examples.
- Fault and naming rules come from one robot.
