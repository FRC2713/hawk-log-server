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

**AI answers after step 1.** Same model and questions, step 1 server. Graded in the last section.

| Question | Run | Calls | Failed calls | Characters returned | Read the match guide first |
|---|---|---|---|---|---|
| 2713's last MAREA match | 1 | 38 | 6 | 94,169 | yes |
| 2713's last MAREA match | 2 | 22 | 1 | 79,884 | yes |
| 2713's last MAREA match | 3 | 27 | 2 | 66,211 | yes |
| 148 Qual 42 | 1 | 32 | 3 | 133,417 | yes |
| 148 Qual 42 | 2 | 30 | 5 | 158,858 | yes |
| 148 Qual 42 | 3 | 37 | 5 | 129,377 | yes |

## Step 2: match links, timer tables and field search

**Links.** The 24 WPILogs in the test library against plan 5's table, which was measured separately on the live server.

| | Result |
|---|---|
| Logs in the plan's table and available here | 20 |
| Linked to the right match | 20 |
| Linked to a wrong match | 0 |
| Largest difference from the plan's timer lag | 0.07 s |
| Timer against robot speed | 0.1 to 0.2 s apart, always the same sign |
| Lowest speed correlation | 0.755 |
| Logs with no match to link: P4 (2), E14, E15, E15 (2) | none linked |
| Hoot logs that took their WPILog's link | 18 of 18 |
| Warnings in "Matches to check" | 0, and 1 after I gave Q12 a wrong number |

Q42's two logs were fitted separately, before and after the restart. Their wall clocks then agree within 0.01 s, which is an independent check of the offset.

Plan 5's thresholds came from these same matches, so this shows that the code reproduces the plan, not that the thresholds suit a new robot or event. Q27, Q33, Q48, Q58 and Q64 at MAREA were not available. No export has cuts or lacks a timer, so those paths have only synthetic tests. Log times in the frame tool were tested up to the video lookup, not with a real video.

**Cost.** Filling links and timer tables for the whole test library (52 logs, 19 exports) took about 6 s at the first start. The server's peak memory for that start and the queries below was 394 MiB.

**Timer for seven matches.**

| | Result | Characters |
|---|---|---|
| Before, from the JSON | `query_too_large` at the 1 GiB limit | |
| After, from `scout_clock` | 1,000 rows at the row limit, under 0.1 s | 51,757 |

**Finding a signal's ID, unit and range.** Eight named signals, five in E11 and three in 148's Q42.

| | Calls | Characters | In the first 10 rows |
|---|---|---|---|
| Before | 16 | 11,101 | 8 |
| After, limit 40 | 8 | 22,845 | 8 |
| After, limit 20 (kept) | 8 | 18,900 | 8 |

Half the calls, but 70% more text. The old search already ranked these signals well. What improved is that the reply holds the field ID that build_query needs. It does not make faults easy to find: "fault" matches 1,070 signals in E15 (3), and the turret's boot fault is number 59.

## Step 3: device problems

**Known cases**, in the order the plan asks for: the ones that did not shape the rules first. Rank is the row's place among the unusual rows that `device_problems` returns for the session.

| Match | Case | Rank | Result |
|---|---|---|---|
| Q48 | 42 and 43 stop, CANdle continues | not ranked | Both "not seen again", 180 s. The shared gap is given to the bus. |
| Q21 | 42 drops out repeatedly | not ranked | 80 silences, none for 43. The shared gap is given to the bus. |
| E11 | 43 drops out, then is gone | 1 of 3 | 3 silences, 138.8 s of it enabled |
| E3 | 43 drops out five times | 1 of 2 | 5 silences, 4.01 s |
| E13 | 20 drops out, then is gone | 1 of 11 | 3 silences, restarted |
| E14, E14 (2) | 52 restarts | 2 of 6, 1 of 3 | 1.68 s and 12.1 s enabled |
| E8 | whole CANivore bus drops out | 1 of 2 | 76 silences, no device blamed |
| E15 (3) | 52 is silent, then restarts | 1 of 4 | 78.41 s, 65.02 s enabled, restarted. Its boot fault is 2nd. |

The Q21 and Q48 Hoot logs are not available here. I read their heartbeat gaps from the live server and ran the same rule on them, for the three devices on that bus.

**Something new:** Q17, which the plan did not list, has 28 silences of device 42 with 22.6 s enabled. The raw samples confirm them, and 43 and the CANdle on the same bus have none. Q12 has three short ones.

**False alarms.** No full match here turned out to be free of dropouts, so there is no clean control for 2713. The three 148 matches have no Hoot logs and show only cameras connecting before the match. E14 (3) and E15 (2), which were never enabled, have no unusual rows. E15, also never enabled, lists 42 and 43 for silences of just over 250 ms, which is the noisiest result.

**Before and after.** The step 1 fault query needed a follow-up query for each fault to find when it happened. It could not see a silent device, and returned ten rows for every match. The new call gives 0 to 11 unusual rows plus one row per routine fault name, in 1,600 to 4,700 characters.

**Cost.** The first start with this build scanned 52 logs in 32 s, with a server peak of 1,169 MiB including the later queries. Step 2's peak was 394 MiB, so the scan is now the largest part of starting an old library.

## Step 3: device names and robot notes

**Names**, against plan 7's table, on the 13 sessions here that have both kinds of log:

| | Result |
|---|---|
| Devices named | 23 of 23: 18 motors, 5 encoders |
| Wrong names | 0, and no device was given two names |
| Sessions that named each device by themselves | 1 to 13. The turn motors are the weakest, at 1 or 2. |
| 148 | None. It has no Hoot logs. |

The rule was designed on these same matches, so this checks the code and not whether it suits another team. It needs AdvantageKit logs of Phoenix readings.

**Search.** Before, "turret" found no Hoot signal, "turret motor" found nothing, and no reply linked device_52 to the turret.

| Search | After |
|---|---|
| `turret velocity`, E11 | `/Turret/Velocity` first. device_52_velocity is among the 9 results. |
| `turret motor`, E11 | device_52_motor_voltage first |
| `hood stator`, Q5 | `/Hood/CurrentStatorAmps` first, device_54_stator_current third |
| `turret`, E15 (3) | 16 changing WPILog signals first, then device_52, labelled Turret |

`device_problems` shows the same names, so E11's first row reads "device_43, Intake Rollers/Follower".

**Robot notes** have no measure, because nobody has written any. Saving, stale edits and backups are tested, and I saved one in the page with a browser at two widths.

**Cost.** The first start of this library took 38.8 s, against 32 s without names, with a server peak of 1,142 MiB.

## Step 3: compare_recording

Plan 8's scoring was chosen after seeing E15 (3), and that was its only known case. So before running it here I chose these measures:

1. **Noise:** range flags on each recording with at least 3 earlier powered ones.
2. **Known changes outside E15:** the turret motor's over-temperature in E14, device 20's faults in E13, and the turret cruise velocity setting in E14 (2).
3. **Simulated faults:** in every such 2713 recording except E15 (3), cut the travel of the hood, intake extension and turret to half, one at a time. Count how often the changed signal is flagged and where it ranks.

It stays only if most simulated cuts are flagged near the top, and ordinary recordings give under about 10 flags.

**The plan's version failed and was not built.** Three rules were run through SQL on the same recordings:

| Rule | Simulated cuts flagged | Where they ranked | Flags on ordinary CANivore logs |
|---|---|---|---|
| Plan 8's score over every signal | 18 of 18 | 1st to 13th | 10 to 73 |
| The same score, motor and encoder readings only, one row per device | 17 of 18 | 1st to 5th | 0 to 11 |
| Steady travel: a position whose earlier ranges agree within 25%, now under 80% or over 125% of them | 18 of 18 | always 1st | 0 or 1 |

Plan 8 measured 0 to 8 flags with at least 7 earlier logs. Here E14 had 26 with 7, and recordings with fewer were worse.

**What was built:** `compare_session`, which uses the steady travel rule on positions in both log types, plus changed tuning values and builds.

| | Result |
|---|---|
| Ordinary 2713 matches with a travel row | 4 of 8, one row each: two wheels, one encoder, one intake setpoint |
| 148 matches with a travel row | 1 of 9: Q42 (2), which a restart cut short |
| E14 (2)'s turret cruise velocity | Listed. It and acceleration are the only two settings. |
| Other sessions with changed settings | Q12 with 1 and E3 with 8. All are tuning values. |
| E14's over-temperature, E13's device 20 | Not here. `device_problems` lists both, so the plan's fault list was left out. |
| E15 (3) | Turret position in both logs, and its target |
| Size and time | 800 to 2,800 characters, under 0.5 s |

**Limits.** The cuts are simulated, and halving a steady range suits this rule. They show it isn't drowned out by other rows, not how often real faults look like this. It can't see a change under 20%, anything that isn't a position, or the first three matches of an event. I chose the third rule after seeing the first two fail, though with the measures already fixed.

**Tests.** 112 passed, 0 failed, 1 ignored: the full suite, two at a time, on the step 3 source. 13 page tests and the six reference queries in evals also pass.

**Was step 3 worth it?** `device_problems` and the names are, because they find real dropouts that the plans missed and say which mechanism they belong to. `compare_session` is useful for settings and builds. Its travel rows are unproven on real faults other than the turret. Robot notes are only as good as what people write in them.

## Step 4: struct values as signals

Each number in a WPILog struct is now its own signal, decoded at import by a small layout parser in `structs.rs`. Nothing has to be published in wpilog-polars.

**Cost**, for the largest WPILog of each robot imported into an empty library. Times are from two runs of each build.

| | E11 (2713) before | after | Q87 (148) before | after |
|---|---|---|---|---|
| Import | 11.7, 11.8 s | 12.7, 12.8 s | 8.5, 8.6 s | 9.3 s twice |
| Peak memory of the server | 329 MiB | 351 MiB | 293 MiB | 314 MiB |
| Database | 45.0 MiB | 56.3 MiB | 50.3 MiB | 57.0 MiB |
| Readings | 2,517,477 | +1,337,459 | 2,137,393 | +523,963 |
| Signals | 612 | 697 | 594 | 705 |

Reprocessing all 24 WPILogs in the test library took 179 s, with a server peak of 1,489 MiB. The database grew from 4,114 to 4,297 MB (4.4%), though Hoot logs make up most of it. Import is limited to 120 s on the server, and the build tested here is unoptimized.

**Reading x, y and heading.**

| | Before (the step 1 recipe) | After |
|---|---|---|
| Found by find_fields | One struct with no unit or range | Three signals with units and ranges |
| Query | Byte slicing, one row per number | `build_query` with three field IDs, one row per time |
| Minimum, maximum and comparisons | Only by decoding every value | In `signal_summaries`, like any number |
| Calls | 2 | 3: find, build and query |

So it takes one more call than the recipe, but no byte offsets, and the result works everywhere a number does.

**Side effects on the earlier steps.**

- Field search still puts all 8 test signals 1st or 2nd. The replies are longer: 25,608 characters, from 18,900 in step 2. Part of that is step 3's device name column. I did not split the two.
- "robot pose" in E11 lists another pose's numbers first. Each pose now takes 3 to 7 rows, so broad searches fill up faster.
- Match links are identical. `compare_session` began to list a constant path target as a setting, so it now ignores robot outputs.

**Tests.** 116 passed, 0 failed, 1 ignored: the full suite, two at a time, on the step 4 source. 13 page tests and the six reference queries also pass. The guide's four queries ran on six real matches and found the right match each time.

## AI answers

How they are graded, decided before grading any: a second model call (`claude-sonnet-5-6`, no tools) sees the question, plan 4's facts and one answer, in random order and without knowing which server it came from. It must quote the answer for each fact it finds, and a script checks that the quote is there. Plan 4's combined facts are split, which gives 9 facts for 2713 and 6 for 148. The video offset isn't counted, because the plan asks for it only if an answer relates the clocks.

All 18 approved runs are used. Two baseline runs were lost when the test server was stopped for low memory, so 2713's and 148's baselines have two runs each.

| Question | Server | Facts, first grading | Facts, corrected | Calls | Failed calls | Thousand characters |
|---|---|---|---|---|---|---|
| 2713's last match | Baseline | 3, 3 of 9 | 3, 3 of 9 | 24, 25 | 5, 2 | 64, 79 |
| 2713's last match | Step 1 | 1, 3, 3 of 9 | 3, 4, 4 of 9 | 38, 22, 27 | 6, 1, 2 | 94, 80, 66 |
| 2713's last match | Step 4 | 6, 6, 6 of 9 | 7, 7, 7 of 9 | 33, 34, 32 | 3, 4, 4 | 97, 105, 125 |
| 148 Qual 42 | Baseline | 3, 3 of 6 | 3, 3 of 6 | 25, 35 | 2, 4 | 140, 172 |
| 148 Qual 42 | Step 1 | 3, 2, 2 of 6 | 4, 4, 3 of 6 | 32, 30, 37 | 3, 5, 5 | 133, 159, 129 |
| 148 Qual 42 | Step 4 | 3, 2, 2 of 6 | 4, 3, 3 of 6 | 36, 34, 44 | 2, 5, 4 | 193, 174, 148 |

No answer made a forbidden claim in the corrected grading. Every quote was found in its answer.

**Why there are two gradings.** The first marked all three step 1 answers about 2713 as the wrong match, although they name Final 2 and cite the right file. Reading the answers showed three bad statements, and two were my mistakes. The grader took "e15" in the file name for a different session. The disabled time was accepted only in log time, not match time. I had also copied the 148 wheel fact as "30 to 55 s" when plan 4 says from about 55 s. I corrected those statements and graded every answer again. The correction came after I had seen the answers, so the first grading is kept here.

**What changed**

- **Turret motor silent for 78 s, and its restart:** in 0 of 2 baseline answers, 0 and 1 of 3 after step 1, and 3 of 3 after step 4. `device_problems` shows both.
- **New build:** 0 of 2, 0 of 3, then 3 of 3. **Smaller turret range:** 0 of 2, 0 of 3, then 2 of 3. `compare_session` shows both.
- **148's drive stopped by a code state at 53 s:** in 0 of 2 baseline answers and all 6 later ones. Plan 4 doesn't list this, and I noticed it while reading, so it isn't in the scores. The raw log confirms the state from 53.1 s and no new drive request after it.
- **Steps 2 to 4 did nothing measurable for the 148 question.** That robot has no Hoot logs, and its step 1 and step 4 scores are about the same.
- **Still missing:** 7 of 8 answers about 2713 don't say that it sat still from about 6 to 24 s, though the guide's third query shows it. No answer about 148 compares its fuel with its other matches.
- **More work per answer:** step 4 used 32 to 44 calls, against 24 to 35 at baseline, and returned more text. Failed calls did not fall: 2 to 5 per run, against 2 to 5. Most were video requests for matches with no video, guessed column names, a session name used as an ID, and functions that aren't allowed.

**What this doesn't show.** Two or three runs per question can't support small differences. 2713's question is about E15 (3), which shaped several plans, so its gain is the best case. The 148 question is the fairer test, and there the gain came from step 1.

## Cost of the device scan at import

E11's CANivore log, 80.5 million readings, into an empty library, two runs each:

| | Step 2 | Step 4 |
|---|---|---|
| Import | 93.8, 93.6 s | 98.2, 94.5 s |
| Peak memory of the server | 662 MiB | 704 MiB |

These builds left the Rust code unoptimized. With it optimized, after merging the contact sheet work:

| | Import | Peak memory |
|---|---|---|
| E11's CANivore log, two runs | 20.0, 21.1 s | 705 MiB |
| E11 WPILog | 3.8 s | 350 MiB |
| 148's Q87 WPILog | 3.4 s | 313 MiB |

Imports are limited to 120 s. This was the development profile with optimization turned on, which keeps checks that a release build drops. It ran on the laptop, not the live server, which may be slower.
