# Plan 3: device problems in one small result

**Status: built on feat/match-analysis**, in `device_problems.rs`. Results are in results.md. Changes from the plan:

- Enabled time is stored as auto and teleop time. The modes text was dropped.
- A sticky fault is left out when its live fault was also seen, so one event gives one row.
- A device whose supply voltage has no steady rate is skipped.
- Hard limits count as routine, with the soft limits.
- The guide calls the tool, so the sticky fault stopgap was not added to the recipes.

Goal: one call that shows when each device stopped reporting and when each fault was really active, separate from sticky faults.

Times are seconds after auto enable unless noted. All live checks used the read-only tools on the older live build. No query I ran failed.

## 1. Problem and evidence

### What the logs contain (checked)

| Item | Finding |
|---|---|
| Hoot fault signals | `<kind>_<id>_fault_<name>` and `<kind>_<id>_sticky_fault_<name>`. All are `double`, holding 0 or 1. `..._fault_field` is a bitmask of the others. |
| Kinds in the library | `device` (motors), `cancoder`, `candle`, `pigeon2`. All 48 Hoot logs have them. |
| Fault rate | About one sample every 0.25 s. A shorter fault can be missed entirely. |
| Heartbeat | Every one of these devices has `<kind>_<id>_supply_voltage`. It repeats steadily: about 4 ms for drive motors and the Pigeon, 5 ms for `device_41`, 20 ms for other motors and CANcoders, 100 ms for the CANdle. |
| WPILog | Logged only when a value changes, so a gap means nothing. `/Drive/Gyro/Connected` has one sample in the whole match. |
| WPILog flags | `.../Connected`, `/SystemStats/BrownedOut`, `/PowerDistribution/Faults`, `/RealOutputs/Alerts/errors`. Nothing covers the turret. |

E15 (3) has 1,014 fault signals in its two Hoot logs, half of them sticky. Excluding `fault_field`, 46 non-sticky ones were active at some point, across all 18 motors. 45 of those are current limits, soft limits, bridge brownout or static brake. The other is device 52's boot fault.

### Device 52 in E15 (3) (checked)

- Last heartbeat at 0.327 and next at 78.739: **silent for 78.41 s**, about 65.0 s of it enabled (11.3 auto, 53.7 teleop).
- `boot_during_enable` is active in two samples, at 78.941 and 79.190.
- Its sticky boot fault is 1 for the whole file, because it was already set. It says nothing about this match.
- Its heartbeat has four other gaps: 2.14 s from -114.1, 9.64 s from -60.9, 0.74 s from 171.6 and 1.38 s from 225.0. **All 22 CANivore devices share those four, starting within 0.02 s of each other.** Only the 78 s gap is device 52's alone.
- `RobotEnable` in the same file has no gap over 0.2 s. So the log kept running while the bus was silent, and a whole-bus gap is a finding of its own.
- Both device 52 and the bus run to the end of the file, so there is no end-of-file ambiguity here.

### The same rule on other matches (checked)

| Match | Result |
|---|---|
| E14 | Device 52 alone silent for 1.68 s from 47.5. |
| E13 | Device 20 silent at 158.1 (1.38 s) and 159.7 (0.89 s), then from 161.8 to the end of the file, 71.5 s before the others stop. The WPILog agrees: module 3 `TurnConnected` goes false three times, 0.8 to 0.9 s later each time. The whole CANivore bus is also silent from -0.3 to 1.16. |
| E11 | Device 43 silent for 5.6 s and 80.0 s, then not seen again, 115 s before device 42's last sample. |
| Q48 | Devices 42 and 43 stop together 180 s before the CANdle on the same bus. |
| Q21 | Device 42 has 81 gaps over 0.25 s, 124 s in total. Its sticky boot fault stays 0. |
| E8 | 72 whole-bus CANivore gaps of about 0.45 to 1.5 s from 124.9 to the end, plus four earlier ones. No single device has its own gap. |

### Is it noisy on an ordinary match?

I picked E3 because it had no unusual faults.

- Listing every active period would be noisy: about 1,000 periods across 41 CANivore fault signals, all limits, bridge brownout or static brake.
- One row per device and fault is still 47 rows of routine faults.
- Unusual faults: none. CANivore device dropouts: none. One whole-bus gap of 1.7 s, long before the match.
- The roboRIO log does show device 43 silent five times (0.40 to 1.73 s, all while the match ran), while device 42's longest interval was 0.038 s. That looks real, so E3 was not clean after all.

So the result must roll up by device and group routine faults. E3 would then give 2 main rows and about 5 grouped rows.

## 2. Recommended design

**Compute periods once at import, store them, and expose a rollup view through one small MCP tool.**

Rules, per Hoot source:

1. Read heartbeats for every `^[a-z0-9]+_\d+_supply_voltage$` field, ordered by time.
2. A gap counts if it exceeds both 250 ms and five times that device's typical interval. Typical interval = time outside candidate gaps divided by intervals outside them, so one pass is enough.
3. Treat a late first sample or early last sample, compared with the bus's first and last heartbeat, as a gap too. Mark an early last sample "not seen again". This is what separates a dropout from the end of the file.
4. Where every device on the bus is silent at once, store one whole-bus period. It needs at least two devices reporting just before the gap, so one surviving device can't stand in for a bus. If `RobotEnable` is silent too, call it a log gap instead.
5. Drop a device gap if what remains outside whole-bus periods is under its limit. Otherwise keep it whole.
6. Fault periods are runs of nonzero samples. A run ends at the first zero or at a heartbeat gap. Never carry a fault across a gap: device 52's stator limit is on in its last sample before the 78 s silence. Store sample counts, not seconds, because of the 0.25 s sampling.
7. A sticky fault counts only if it goes from 0 to 1 inside the file ("latched"). One already set at the start is only counted.
8. Take auto, teleop and disabled from `RobotMode` in the same file. That needs no alignment. (I confirmed its values and edges in E15 (3) only.)

For WPILog, store periods where a boolean ending in `Connected` goes false after being true (skip `/SystemStats/NTClients/`), and where `BrownedOut` is true. Values hold until the next change. Never infer a dropout from a WPILog gap.

Mark as routine: `stator_curr_limit`, `supply_curr_limit`, `bridge_brownout`, `*_soft_limit`, `*_hard_limit`, `static_brake_disabled`. Everything else is unusual. In the 24 MAREA sessions with Hoot logs, only 8 have any unusual active fault.

### Alternatives

| Option | Why not |
|---|---|
| View over `records` | Recomputes over up to 2.5 million heartbeat rows on every read. It must also find fields by name pattern, while the queries that worked for me used literal IDs. A client joining it carelessly could repeat the memory failure. |
| MCP tool that computes live | Same cost per call, and SQL can't reuse the result. |
| Recipe only | Needs several queries and the whole-bus comparison. The chat never read that far. Still worth adding one as a stopgap, below. |

**Stopgap that works today**, using summaries only: sticky faults with `min_value = 0 AND max_value > 0`. It returns just 14 rows across the whole event, including the boots in E14, E13, Q27 and Q33. It cannot see E15 (3), where the fault was already latched. Pair it with comparing each `supply_voltage` sample count and `last_us` with its neighbours'.

### Cost

- Heartbeats: 1.18 million rows for both E15 (3) Hoot logs, 2.47 million for the largest source (P4 (3), 109M observations). Two integers per row if read by `field_key`.
- Active fault fields: at most 122,530 rows in any source, after using `field_stats` to skip fields that were never nonzero.
- My largest single query windowed 1.29 million rows on a 57M-observation source and returned normally. I could not see its memory use.
- The query that failed in the chat was a different shape: many aggregates plus quantiles over raw currents. This design avoids that. The memory plan should confirm.

## 3. Changes by file

**`src/core/store/schema.sql`**

```sql
CREATE TABLE IF NOT EXISTS telemetry.device_scans (
    source_id VARCHAR PRIMARY KEY, devices INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS telemetry.device_periods (
    source_id VARCHAR NOT NULL,
    device VARCHAR,            -- NULL means the whole bus
    problem VARCHAR NOT NULL,  -- silent, log_gap, fault, latched, disconnected, brownout
    signal VARCHAR NOT NULL,   -- raw field name
    start_us BIGINT NOT NULL, stop_us BIGINT NOT NULL,
    samples BIGINT, enabled_us BIGINT, modes VARCHAR,
    returned BOOLEAN);         -- false: not seen again
```

- `device_scans` separates "checked, nothing found" from "never checked".
- View `device_periods` adds session, source label and session times from `sources`, so offset edits apply at once.
- View `device_problems` has one row per source, device, problem and signal: `periods`, `total_us`, `longest_us`, `enabled_us`, `samples`, first start, last stop, `modes`, `returned`, `routine`, and `restarted` (a boot fault within 2 s of a return).

**`src/core/store/devices.rs`** (new, modelled on `summaries.rs`)

- `insert(conn, source)`: read heartbeats with literal `field_key`s, `ORDER BY field_key, source_time_us`, streaming into Rust and keeping only the previous time and the gap list. Then read the active fault fields and mode text.
- `find_silences(beats, log_beats) -> Vec<Period>`: a pure function holding rules 2 to 5.
- `fill_missing(conn)`: sources absent from `device_scans`, one at a time.

**`src/core/store.rs`**

- `finish_decode`: call `devices::insert` after `summaries::insert`, in the same transaction.
- Reprocess: delete both tables' rows for the source beside `telemetry.field_stats`.
- `Store::open`: call `devices::fill_missing` after `summaries::fill_missing`, so the existing library gets results without new uploads. The first start will be slower.

**`src/mcp.rs`** (being edited by the contact sheet agent; add after that lands)

- New tool `device_problems {session_id}`: "Devices that stopped reporting and faults that were active in a session. Check this first when a mechanism misbehaves." It is one fixed SELECT, like `knowledge_get`.
- Order: one coverage row per source, then unusual rows by enabled time, then routine faults grouped by name with a device count.
- Mention it in the server `instructions`.

**Guides**: `src/mcp/query.md` gets the two views and these limits: faults are sampled every 0.25 s, sticky faults may predate the file, WPILog gaps mean nothing. `src/mcp/recipes.md` gets the stopgap. `skills/hawk-log-server/SKILL.md` gets one line (also in flux).

### Expected result for E15 (3)

| Source | Device | Problem | Detail |
|---|---|---|---|
| canivore | device_52 | silent | 1 period, 0.33 to 78.74, 78.4 s, 65.0 s enabled, returned, restarted |
| canivore | device_52 | fault `boot_during_enable` | 1 period, 2 samples, 78.94 to 79.19, teleop |
| canivore | whole bus | silent | 4 periods, about 13.8 s, all disabled |
| rio | whole bus | silent | 1 period, -60.95 to -50.60, about 10.3 s, disabled |
| both | grouped | routine faults | For device 52: supply limit 68 samples, stator limit 54, bridge brownout 33, reverse soft limit 2, forward soft limit 1 |

Every number here was measured, except that `restarted` and the layout come from the proposed rules.

## 4. Tests

Pure function, tiny arrays:

- Three devices, one with its own gap: one `silent` period with exact start and stop.
- All devices silent together with edges 20 ms apart: one whole-bus period, no device periods.
- A device gap that contains a whole-bus gap: device period kept whole, plus the whole-bus period.
- A device stops early: `returned = false`. All stop within the limit: nothing.
- A 100 ms heartbeat with a 300 ms gap: nothing. A 20 ms heartbeat with a 300 ms gap: one period.
- One device on the bus, or only one still alive: no whole-bus claim.
- `RobotEnable` silent as well: `log_gap`.

Store level, rows inserted directly as the `batches.rs` test does (no Hoot fixture has a dropout):

- Fault on in the last sample before a gap: `stop_us` is that sample and `samples = 1`.
- Sticky already 1: no row. Sticky 0 to 1: one `latched` row.
- WPILog flag true, false, true: one `disconnected` period. A long gap in an on-change field: nothing.
- Changing the offset moves session times without a recompute.
- Reprocessing leaves no duplicates. `fill_missing` runs once. A failed upload leaves both tables empty (extend the existing rollback test).
- MCP: exact rows for a small session, a coverage row when nothing is found, and the tool count in `src/mcp/tests.rs`.

Then compare against the E15 (3), E13 and E8 numbers above on a copy of the library, one source at a time under a memory cap.

## 5. Size, risks, dependencies

Size: medium. One new module, two tables, two views, one thin tool.

- **Thresholds come from one robot.** The other robot in the library, tempest, has no Hoot logs. 250 ms fits these matches but may need tuning.
- **Silence has several causes.** Power loss, CAN wiring and a CANivore problem can look alike. Say "stopped reporting", not "lost power". `restarted` supports power loss, but its absence proves nothing.
- **Routine faults can matter.** Grouping keeps their counts visible.
- **Short faults can be missed**, since sampling is every 0.25 s.
- **Startup backfill** covers 48 Hoot logs. Its time and memory are unmeasured. Measure one source first.
- Depends on the memory plan for confirmation and on contact sheets landing in `mcp.rs`. A plan that gives devices friendly names ("turret" for device_52) should also feed this result.

### Not checked

- Peak memory of any query, or the design on a real library.
- What `/PowerDistribution/Faults` bits mean. In E15 (3) it reads 8388608 from 120 s before auto to the end, and the sticky value has all 28 bits set. In Q21 it has 663 samples. I left it out.

## 6. Questions for the user

1. Is bridge brownout routine for this robot? It appears on 4 to 13 motors in every full match. I grouped it.
2. Should `/RealOutputs/Alerts/errors` text be included? It named the lost motor in E13, but it is team-written text. I left it out of the first version.
3. Were the device 42 and 43 dropouts (E3, E11, Q21, Q48) already known? They would be a good check of the thresholds.
