# Results: does each change help?

Measured on a small local library, not the live one. Runs are on a Windows laptop with an unoptimized server build, so times compare steps with each other and say nothing about the live server.

## Setup

- **Library:** 2713's MAREA recordings P4 (2), Q5, Q12, Q17, Q21 (WPILog only), E3, E8, E11, E13, E14, E14 (2), E14 (3), E15, E15 (2) and E15 (3), plus all ten 148 recordings from TXCMP2. Robot, session and source IDs match the live library.
- **Not available locally:** Hoot logs for Q21, Q27, Q33, Q48, Q52, Q58, Q64 and Q75, and WPILogs for Q27, Q33, Q48, Q58 and Q64. Where a result for these is listed, it says where the data came from.
- **Scouting:** the 19 public FRC Vision Scout exports that match these logs.
- **Server limits:** 2 threads, 1024 MiB of memory, 2048 MiB of spill, inside a 3.5 GB Windows job. The live server has 3072 MiB and 8192 MiB.

## What is measured, decided before seeing any "after" number

| Step | Measure | Helps if |
|---|---|---|
| 1 | The chat's seven failed calls, replayed. Each one is *works*, *usable error* (names the fix) or *dead end*. | No dead ends |
| 1 | Fourteen other calls that returned a misleading or empty reply | No dead ends |
| 1 | The guide's SQL, run for two E15 (3)-free matches as well as E15 (3) | Right match, offset and order each time |
| 2 | Calls and characters needed to get a field's ID, unit and range, for eight named signals on both robots | One call, signal in the first 10 rows |
| 2 | Log to match links: right, wrong and missing, against plan 5's table, with non-matches as controls | No wrong link, every lag within 0.2 s |
| 2 | Peak memory to read the video timer for seven matches | No growth with the number of matches |
| 3 | Rank of each known dropout, and unusual rows on matches with none. Judged on E3, E11, E13, E14, Q21 and Q48 before E15. | Known cases in the top 3, few rows elsewhere |
| 3 | Device names found, against plan 7's table, and wrong names | No wrong name |
| 3 | `compare_recording` flags on ordinary matches, and the rank of changes in matches other than E15 | Known changes near the top, under about 10 flags elsewhere |
| 4 | Import time, database size and peak memory per log, and calls to read x, y and heading | Cost is small for one plain query |
| 0, 1, 4 | AI answers to two questions, three runs each, graded against plan 4's facts | Reported as raw results only |

## Baseline (commit ed86e62)

**Tool replies.** Replayed by script against a server built from ed86e62, before any code change. "Usable" means the reply names a fix that works.

| Calls | Works | Usable error | Dead end |
|---|---|---|---|
| The chat's seven failures | 1 (time ranges joined to `records`, fixed earlier by the view rewrite) | 1 (ambiguous `session_id`) | 5 (matches with a robot, `approx_quantile` twice, `base64` twice) |
| Fourteen other calls | 0 | 0 | 14 |

Five of the fourteen returned `ok` for a wrong robot ID or repeated each session, so nothing showed that the reply was misleading.

**AI answers.** `claude-sonnet-5-6`, natural question only. Runs after the first used the saved baseline program while source edits were under way.

| Question | Run | Calls | Failed calls | Characters returned |
|---|---|---|---|---|
| 2713's last MAREA match | 1 | 24 | 5 | 64,404 |
| 2713's last MAREA match | 2 | 25 | 2 | 78,999 |

Run 3 is not valid. Another program took most of the machine's memory, the memory guard stopped the test server and the client lost its connection. One run of the 148 question was also lost this way. Both count towards the 18 approved runs, so 14 remain.

## Step 1: usable errors, matches with a robot, match guide, position recipe

**Tool replies.** Same script and library. The `discover` call now passes the wrong ID as `session_id`.

| Calls | | Works | Usable error | Dead end |
|---|---|---|---|---|
| The chat's seven failures | before | 1 | 1 | 5 |
| | after | 6 | 1 | 0 |
| Fourteen other calls | before | 0 | 0 | 14 |
| | after | 4 | 10 | 0 |

**Match guide queries.** All eight queries were run for E15 (3), Q12, Q17, E8, E11, and 148's Q29, Q42 and Q87.

- The match query put the right match first 8 times out of 8. The next candidate was at least 1,720 s away.
- The clock query matched plan 5's speed lag within 0.1 s on all five 2713 matches, with a fit of 0.88 to 0.98.
- 148 logs no signal named `MeasuredLinearSpeed`, so the clock query has nothing to run on there. The guide does not solve this. Step 2's match timer should.
- The fault query is weak. It listed E15 (3)'s boot fault third of ten, but ordinary matches also return ten rows, mostly brownouts seen in few recordings. Step 3 has to do better than this.

**Tests.** 88 passed, 0 failed, 1 ignored: the full suite, two at a time, on the step 1 source.

This shows that the calls no longer stop a client. It does not show that answers improve. That is what the AI runs are for.
