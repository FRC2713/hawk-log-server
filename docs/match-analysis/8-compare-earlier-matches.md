# Plan 8: compare a recording with earlier matches

**Status: a simpler version was built on feat/match-analysis**, as `compare_session` in `src/mcp/compare.sql`. Results are in results.md. Changes from the plan:

- The score below was not used. On recordings that did not shape it, it gave 10 to 73 flags.
- Travel is reported only for positions that had a steady range in at least 3 earlier recordings.
- It takes a session and compares each of its recordings, like `device_problems`.
- Live faults are left to `device_problems`.
- Enabled periods decide whether a WPILog was powered. Motor voltage does it for Hoot logs.

**Recommendation: build it, as one read-only MCP tool over the existing `signal_summaries`.** With changes split by kind and each one scored against how much the earlier logs differ from one another, the turret is the top device in E15 (3) in both the CANivore log and the WPILog. No unrelated signal ranks above it. Most ordinary matches produce 0 to 8 range flags out of about 1,800 (CANivore) or 410 (WPILog) numeric signals. One plain "biggest change" ranking does poorly: the turret limit lands at 42.

## 1. Problem and evidence

All results come from summary queries on the live server (snapshot 124). The only records read were build strings, five recordings in all.

- `device_52_pid_position_reference` spans at least 361 degrees in all 18 earlier powered MAREA CANivore logs, and 139 degrees (+/-69.6) in E15 (3).
- The chat reported this only in its last answer, comparing E13 and both E14 logs (claude2.txt line 5372).
- **New:** in the same match the robot code asked for more, not less. WPILog `/RealOutputs/Turret/setpoint/commandedAngle` reached +/-300 degrees, against -210 to +213 before. `/Turret/Position` reached only -83 to +78 degrees.
- **New:** the motor's forward and reverse soft limit faults were both active. Reverse had never been seen before, and forward only in Q21.
- Inferred: a tighter soft limit in the new build stopped the turret short of its commands. No logged tuning value changed, so the logs do not confirm the cause.

### Ranking 1: one list, robust z-score of min, max and mean (does poorly)

Median and MAD over 18 earlier CANivore logs, with a floor of 2% of the usual span. 74 of 1,781 signals score above 5.

| Signal | Rank | What is above it |
|---|---|---|
| `device_52_fault_boot_during_enable` | 9, in a 17-way tie | 8 sticky fault fields |
| `device_52_pid_position_reference` | 42 | mostly sticky faults, single-sample faults and PID terms |
| `device_52_position` | 44 | same |

### Ranking 2: split by kind, scored against the earlier spread (works)

- **Narrower:** `ln(smallest earlier span / this span) / ln(largest earlier span / smallest earlier span)`, with a denominator floor of 0.1.
- **Outside:** distance beyond the earlier min or max, divided by how much that min or max varied between earlier logs, with a floor of 5% of the usual span.
- Flag scores above 1, meaning "further out than the earlier logs are from one another".

This needs no name list for wheel and roller positions, because their spans already vary a lot between matches.

E15 (3), every CANivore signal flagged:

| Rank | Kind | Signal | Score |
|---|---|---|---|
| 1, 2 | narrower | `device_52_rotor_position`, `device_52_position` | 7.99 |
| 3 (tie) | narrower | `device_52_pid_position_reference`, `device_52_pid_velocity_reference` | 7.40 |
| 5 | narrower | `cancoder_53_position` | 2.46 |
| 6 | outside | `device_52_supply_voltage` | 1.73 |
| 7 | outside | `device_52_motor_voltage` | 1.71 |

E15 (3), every WPILog signal flagged:

| Rank | Kind | Signal | Score |
|---|---|---|---|
| 1, 2 | narrower | `/Turret/RawRotorPosition`, `/Turret/Position` | 6.97, 6.96 |
| 3 to 5 | outside | `boundedAngle`, `setMotionMagicSetpointImpl/position`, `OTF/targetAngleDegrees` | 6.08 |
| 6 | outside | `/RealOutputs/Turret/setpoint/commandedAngle` | 2.97 |
| 7 | narrower | `/Turret/cancoder/Position` | 2.35 |
| 8 | narrower | `/SystemStats/CANBus/TxFullCount` (unrelated) | 1.82 |
| 9 | outside | `/Turret/AppliedVolts` | 1.63 |

### Ranking 3: live faults, fewest earlier logs first

40 live (not sticky) faults were active in E15 (3).

| Rank | Fault | Earlier logs with it |
|---|---|---|
| 1 | `device_52_fault_reverse_soft_limit` | 0 of 18 |
| 2 | `device_52_fault_forward_soft_limit` | 1 of 18 (Q21) |
| **3** | **`device_52_fault_boot_during_enable`** | **2 of 18 (E14, E14 (2))** |
| 4 | `device_51_fault_stator_curr_limit` | 6 of 18 |

A "never seen before" rule would miss the boot fault here, because it began in E14. Show faults seen in two or fewer earlier logs. In E14 itself the boot fault ties for first, two matches before E15 (3).

### Noise check: every MAREA match with at least 7 earlier logs

Signals with score above 1. Rare faults are live faults seen in two or fewer earlier logs.

| Match | CANivore narrower / outside | WPILog narrower / outside | Rare faults |
|---|---|---|---|
| Q48 | 2 / 1 | 1 / 7 | 1 |
| Q52 | 0 / 13 | 0 / 4 | 0 |
| Q58 | 0 / 2 | 0 / 1 | 4 |
| Q64 | 0 / 8 | 0 / 6 | 2 |
| Q75 | 0 / 2 | no WPILog | 2 |
| E3 | 0 / 5 | 0 / 8 | 1 |
| **E8** (ordinary) | 0 / 1 | 0 / 3 | 1 |
| **E11** (ordinary) | 0 / 0 | 0 / 0 | 0 |
| E13 | 1 / 2 | 0 / 4 | 5 |
| E14 | 0 / 18 | 0 / 3 | 2 |
| E14 (2) | 4 / 0 | 1 / 2 | 1 |
| **E15 (3)** | **5 / 2** | **4 / 5** | **3** |

- Some flags in ordinary matches are real. Q64 follows a turret gain change, and E14 has the turret motor's first over-temperature fault (95 C).
- The 24 roboRIO CAN logs give 0 to 3 flags per match, and none for E15 (3).
- With only 5 or 6 earlier logs it gets noisy: up to 15 narrower and 27 outside (Q33).
- Second data set: the other robot's WPILogs at txfor and txcmp2, scored within each event. With 7 or more earlier logs, 0 to 6 narrower and 0 to 4 outside.

**Limits of this evidence.** I chose the scoring after seeing the turret case, and there is only one known fault of this kind to test on. The second robot checks the noise level, not the ability to find faults. A simpler rule tried first (span under 80% of the smallest earlier span) also ranked the turret reference first, but gave 32 flags in E14 (2), mostly timestamps and temperatures.

### What the comparison needs to be right

- **Leave out recordings where nothing was powered.** WPILog P4 (2) is 123 s long and was never enabled. A 120 s length rule kept it, and the WPILog turret finding vanished. A motor voltage span above 4 V separates them cleanly: unpowered logs are at most 0.17 V, powered logs at least 26.7 V. Hoot files here have no `DS:enabled` signal, so `periods` cannot do this for them.
- **Know which logs are earlier.** Nothing in `sources` gives a recording time, and `session_date` is empty for these logs. I used the time in the filename.
- **Keep tuning constants, in their own list.** Against the previous log, and without network ports and driver station position, only 6 of 17 WPILogs had any change. They include turret P 550 to 80 at Q64 and turret cruise velocity 20 to 10 at E14 (2).

## 2. Design

New tool `compare_recording(source_id)`. It compares one recording with the same robot's earlier powered recordings from the same event and logger, and returns:

- the earlier recordings used, and any left out with the reason
- the build of this recording and the previous one, if logged
- `ranges`: score above 1, grouped by device or subsystem, best group first
- `faults`: live faults active here and in two or fewer earlier logs
- `settings`: values constant in both this and the previous powered recording, but different

Drop timestamps and sticky faults, and put temperatures last. With fewer than 7 earlier logs, still answer and add a warning. The description should say these are leads to check in `records`, not findings.

| Option | Verdict |
|---|---|
| **MCP tool** | Recommended. One call, with exclusions and ordering that a client would likely get wrong. No new stored statistics. |
| Guide recipe | Works today with the SQL below, but it is about 25 lines with traps. The chat had the query guide, which says to use `signal_summaries` across sessions, and still compared only three logs at the end. Use it as a stopgap. |
| Precomputed results | Not worth it. The library has 81,590 summary rows in total and the query runs within the live limits. Stored results go stale whenever an earlier log is imported, moved or edited. |

**If only the smallest step is wanted:** a recipe listing signals whose span is under half the smallest earlier span. On CANivore E15 (3) that returns 8 rows, all turret, with the position reference first. Ordinary matches from Q52 on return 0, and E14 (2) returns 1.

**Per-period summaries: not now.** Disabled time can only widen a min-to-max range, so it hides changes rather than inventing them. It does distort means, so the tool ignores means. The cost would be up to four times the summary rows (about 326,000) and a second pass over each recording at import, up to 109M samples for the largest. Hoot files would also need enable times from the aligned WPILog, so results would have to be rebuilt when alignment changes. I did not measure import time or memory.

## 3. Changes

- `src/core/store/schema.sql`: add `recorded_us BIGINT` to `source_events` and expose it in the `sources` view.
- `src/core/store/event.rs`: fill it in `store` and `refresh`. Use `hoot_headers.start_epoch_us` for Hoot. For WPILog use the last valid epoch sample minus its log time. Fall back to the filename time. Derive `recorded_year` from it instead of storing both.
- `src/core/store/compare.rs` (new): `Reader::compare_recording(source_id)`. Run the baseline, range, fault and settings queries in one read transaction and return typed rows. Read build strings by exact `field_id`, since text values are not in `signal_summaries`.
- `src/mcp.rs`: add the tool to `tools()`, the `Tool` enum and `run`, plus one sentence in `instructions`: "To find what changed since earlier matches, call compare_recording first." **This file is being edited by another agent.**
- `src/mcp/query.md`: say when to use it and what it cannot see. `skills/hawk-log-server/SKILL.md` (also in flux): add it as the first step of a match review.

Response row for `ranges`: `group, field_id, name, declared_type, change (narrower|outside), score, min, max, earlier_min [low, high], earlier_max [low, high]`.

Prototype for `ranges`, as run on the live server apart from the placeholders:

```sql
WITH powered AS (
  SELECT source_id FROM signal_summaries
  WHERE regexp_matches(name,'^device_\d+_motor_voltage$|/AppliedVolts$') AND max_value-min_value>4 GROUP BY source_id
), s AS (
  SELECT source_id, session, source_label, regexp_extract(filename,'\d\d-\d\d-\d\d_\d\d-\d\d-\d\d') AS ts
  FROM sources WHERE robot_id='ROBOT' AND event_code='EVENT' AND source_id IN (SELECT source_id FROM powered)
), v AS (
  SELECT s.*, x.name, x.declared_type AS ty, min_value AS lo, max_value AS hi, max_value-min_value AS sp
  FROM s JOIN signal_summaries x ON x.source_id=s.source_id AND x.finite_count>0 WHERE NOT contains(name,'fault')
), p AS (
  SELECT t.name, any_value(t.lo) AS lo, any_value(t.hi) AS hi, any_value(t.sp) AS sp, count(*) AS earlier,
    min(b.lo) AS lo0, max(b.lo) AS lo1, min(b.hi) AS hi0, max(b.hi) AS hi1, min(b.sp) AS s0, max(b.sp) AS s1, median(b.sp) AS sm
  FROM v t JOIN v b ON b.source_label=t.source_label AND b.name=t.name AND b.ty=t.ty AND b.ts<t.ts
  WHERE t.source_id='SOURCE' GROUP BY t.name
)
SELECT *, CASE WHEN s0>0 AND sp<s0 THEN ln(s0/greatest(sp,s0*1e-3))/greatest(ln(s1/s0),0.1) ELSE 0 END AS narrower,
  CASE WHEN sm>0 THEN greatest((lo0-lo)/greatest(lo1-lo0,0.05*sm),(hi-hi1)/greatest(hi1-hi0,0.05*sm)) ELSE 0 END AS outside
FROM p ORDER BY greatest(narrower,outside) DESC LIMIT 40
```

## 4. Tests

Insert small rows straight into `source_files`, `fields` and `telemetry.field_stats`. No log files are needed.

- Eight earlier logs with spans 360 to 410 and a target of 139: flagged narrower and ranked first.
- A roller position whose earlier spans run from 15 to 71, with a target of 11: not flagged.
- An unpowered earlier log with zero span: listed as left out, and the first result is unchanged.
- Later logs, other events, other robots and other logger labels: never used.
- A fault in 2 of 8 earlier logs is returned, one in 3 of 8 is not, and sticky faults never are.
- A constant changed from 20 to 10 appears in `settings`. An unchanged one does not.
- Six earlier logs: results plus the warning. No earlier logs: an empty result that says why. Unknown source: `not_found`.
- `recorded_us` for a Hoot header, a WPILog epoch signal and the filename fallback.

After building, rerun E15 (3), E11 and E8 on a copy of the library and compare with the tables above.

## 5. Size, risks, dependencies

**Medium.** Recording time is the only stored change.

- Finding powered recordings depends on motor voltage names. If none match, use all recordings and warn.
- It misses short events with a normal overall range, slow drift, text and boolean signals (including WPILog faults logged as booleans), and struct values. It also missed the smaller change in turret range between Q48 and Q52 (-208 to -179 degrees, score 0.76).
- A lasting change stops being flagged once it is in the earlier logs. Reporting build and settings changes partly covers this.
- Clients may present flags as causes. The tool description has to counter that.
- It fits well with any plan that maps device numbers to mechanism names, since "device_52" alone means little. It touches the same parts of `src/mcp.rs` as other tool plans.

## 6. Questions for the user

1. Should earlier logs come from the same event only (tested here), or from all events that season (not tested)?
2. Should practice recordings count as earlier logs? P4 is included here.

## Corrections to the brief

- **The build changed twice between E14 (2) and E15 (3), not once.** E14 (2) ran `f812b834` (built 17:58:39 EDT), the short E15 log ran `4cb24d02` (18:24:36), and E15 (3) ran `dbe4edf9` (18:26:07). The motors were never powered in E15 or E15 (2), so E15 (3) is the first match data from either new build.
- The turret facts and the three boot fault recordings in the brief are confirmed. E13 has the same fault type on a different motor, `device_20`.
