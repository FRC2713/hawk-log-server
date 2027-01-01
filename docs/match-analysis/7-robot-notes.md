# 7. Robot facts: device names from the logs, plus robot notes

**Status: built on feat/match-analysis**, in `device_names.rs` and `device_names.sql`. Results are in results.md. Changes from the plan:

- A session that can't name a device uses the name from the robot's nearest recording that could. Most sessions can't name every turn motor.
- One name per device. When a group repeats its leader's readings, the longer name is kept.
- Steering encoders take the name of the motor they move with.
- `find_fields` returns `device_name` on each row instead of a separate list of devices.
- "motor" needs no special handling. "turret motor" finds device_52_motor_voltage.
- Robot notes have their own table, and are in backups but not in cloud uploads.

## 1. Problem

Checked on the live server unless marked otherwise.

- Knowledge is one text body per session. There is no place for a fact about the robot. Knowledge is empty for every robot.
- `find_fields("turret")` returns 41 names, all from the WPILog. None is `device_52`. `find_fields("turret motor")` returns nothing.
- With the default limit of 20, `find_fields("turret")` returns 17 tuning constants, AtTarget, LatencyPeriodSec and currentCommand. `/Turret/Position` is cut off, because ties sort alphabetically.
- No Phoenix metadata names a mechanism. Hoot field metadata has `device: "TalonFX-52"`, `bus` and `units`, and its inner `metadata` is `{}` for all fields on robot 2713. WPILog metadata has only `source` and sometimes `unit`.
- Robot 148 does record names. It logs signals such as `/RealOutputs/CANStatus/Turret_ID9`. It has no Hoot logs, so there is nothing to join them to today.
- In the transcript, the chat ran `knowledge_search` for the robot early (line 558) and got no rows. A robot note would have reached it there.

### The device map can be derived

AdvantageKit logs the values it reads from Phoenix, so the same CAN readings are in both files. After unit conversion the extremes are identical, not just similar. Turret, E15 (3):

| WPILog | Range | Hoot | Range |
|---|---|---|---|
| /Turret/AppliedVolts | -23.84 to 9.35 V | device_52_motor_voltage | -23.84 to 9.35 V |
| /Turret/CurrentStatorAmps | -178.84 to 135.2 A | device_52_stator_current | -178.84 to 135.2 A |
| /Turret/Position ÷ 2π | -0.22949 to 0.21802 rot | device_52_position | -0.22949 to 0.21802 rot |
| /Turret/cancoder/Position ÷ 2π | -3.14746 to 3.20801 rot | cancoder_53_position | -3.14746 to 3.20801 rot |

I ran one rule over all 2713 sessions using only `signal_summaries`:

- For each WPILog mechanism and each TalonFX in the same session, compare minimum and maximum for voltage, stator, supply and torque current, position, rotor position and velocity. Convert radians to rotations.
- Count extremes equal to within 0.01%. Ignore values under 0.05.
- Name the device when it leads the next candidate by at least 2 matching extremes.

| Mechanism | Device | Sessions with a clear match |
|---|---|---|
| Turret | 52 (encoder: cancoder_53) | 17 |
| Hood | 54 | 18 |
| Feeder | 44 | 20 |
| Dye Rotor | 45 | 17 |
| Flywheels, follower | 50, 51 | 16, 17 |
| Intake Extension leader, follower | 40, 41 | 18, 13 |
| Intake Rollers, follower (rio bus) | 42, 43 | 19, 18 |
| Module 0 drive, turn | 10, 11 (encoder 12) | 10, 3 |
| Module 1 drive, turn | 13, 14 (encoder 15) | 12, 2 |
| Module 2 drive, turn | 16, 17 (encoder 18) | 15, 3 |
| Module 3 drive, turn | 19, 20 (encoder 21) | 12, 3 |

How far to trust it:

- **Mechanisms and drive motors: high.** At a lead of 2, no session gave any mechanism a different device.
- **Turn motors: medium.** The right answers never conflicted, but only 2 or 3 sessions per module pass. The four modules behave alike, and `TurnPosition` is a struct with no summary. A time correlation for Module 0 in the E15 (3) auto also ranked device_11 first, but weakly (0.75 against 0.71 for device_17). I tested only that module this way.
- **Turn motor to CANcoder: high.** Position ranges in the same Hoot file agree within 0.012 rotations in 18 or 19 sessions per pair. One session gave a wrong pair for cancoder_18, 0.27 rotations apart, so a cutoff of 0.02 removes it.
- **Looser rules fail.** Picking the nearest range without exact matches gave the wrong turn motor in more than half the sessions. Matching any WPILog number to any device added false names, mostly in one session each. I think that was an idle session but did not confirm it.
- Pigeon 60 does not match `/Drive/Gyro` exactly, and CANdle 61 has nothing to match. Their raw names already say what they are.
- This works because 2713 logs Phoenix readings through AdvantageKit. I could not test it on a second robot.

### Limits change, so do not store them as fixed facts

Turret range by session start time:

| Sessions | Turret motor reference |
|---|---|
| Q5 to Q48 | about -208° to +187° (one peak at +201°) |
| Q52 to E14 (2) | about -180° to +187° (E8 and E11 reached -190°) |
| E15 (3) | -69.6° to +69.6°, while the code's boundedAngle ran -300° to +300° |

A note saying "travel is ±180°" would have been wrong twice in one event. Gearing did hold: 24.27 rotor turns per turret turn in every session where it moved, including E15 (3).

IDs change too. Robot 148 logs one Rotor motor in 18 sessions, and separate RotorArm and RotorFloor motors in the other 10. Its names include `Rotor_ID2`, `RotorArm_ID2` and `RotorFloor_ID14`, so ID 2 has had two names. I did not check which came first. It also uses ID 12 for both the hood and a drive motor, so an ID alone is not a unique key.

## 2. Recommended design

Do both, but type in only what the logs cannot show.

1. **Device names, derived.** Compute them per session when logs are imported, like alignment. They are results from the logs, not saved knowledge, so the "only save at the user's request" rule is not involved. A renumbered device gets its new name from the first session that shows it.
2. **Robot notes, typed.** One short text per robot, saved only when the user asks. It holds what logs cannot show: where zero points, which corner Module 0 is, known quirks. Ask for a date beside anything that can change.

**Main alternative: a typed table of id, name and mechanism.** Not recommended. It repeats what the logs already prove, someone must keep it current through a season, and a stale row would be trusted. Notes cover the few devices that cannot be matched. Add a table later only if a team without AdvantageKit logs needs one.

### How a client sees it without an extra step

- `list_robots`, the first call in the server instructions, gains `notes` and `devices`. `devices` is one compact string: `device_52 Turret; cancoder_53 Turret/cancoder; device_54 Hood; …`, well under 1 KB for 2713.
- `find_fields` matches device names as well as raw names. "turret velocity" finds `device_52_velocity`.
- `knowledge_search` returns robot notes as well as session knowledge.
- Leave `discover` alone. It has one row per recording and would repeat the same text about 70 times.

## 3. Changes by file

**src/core/store/schema.sql**

- `robots`: add `notes VARCHAR NOT NULL DEFAULT ''`.
- New table `device_names(source_id, device, name, matched INTEGER, runner_up INTEGER, PRIMARY KEY(source_id, device, name))`. `source_id` is the Hoot recording, which also separates buses.
- New view `devices`: robot_id, source_label, device, name, sessions, first_session, last_session. Order by `hoot_headers.start_epoch_us`. If a device has had two names, show both rows.

**src/core/store/devices.rs (new)**

- `refresh(conn, session_id)`: delete and rebuild the session's rows from `telemetry.field_stats` and `fields`. It never reads samples.
- Choose what to compare from the last part of the WPILog name and its `unit`: volts, stator, supply and torque amps, position, rotor position, velocity. Mechanism is the rest of the path. For `/Drive/ModuleN/DriveX` and `TurnX`, add Drive or Turn.
- Treat a bare `CurrentAmps` as stator current. That matched for 2713's modules.
- Name CANcoders two ways: by matching WPILog encoder signals, excluding absolute position because every encoder spans ±0.5; and by pairing with a motor in the same file (range over 0.25 rotations, both ends within 0.02).
- If leader and parent paths tie, as with Intake Extension, keep both names.

**src/core/store.rs**: call `refresh` in `finish_decode` after `summaries::insert`. Delete the source's `device_names` rows in `reprocess`. Fill missing sessions in `open_with_options`, beside `summaries::fill_missing`.

**src/core/store/catalog/moves.rs**: refresh both sessions after a split. `device_names` follows `source_id`, so a whole-session move needs nothing.

**src/core/store/catalog.rs**: `ensure_session` uses `INSERT INTO robots VALUES (?, ?, ?, ?)`; name the columns. Add robots with notes and devices to `Catalog`.

**src/core/store/knowledge.rs**: add `save_robot_notes(robot_id, expected, body)` with the same stale-text check and revision update. Limit 4 KiB, because the text goes out with every `list_robots`.

Do not put robot notes in `Metadata`. `decide` compares the whole struct, so one edit to a robot note would turn every uploaded recording into a conflict.

**src/core/store/archive.rs**: add robot notes to the manifest and raise the version to 4.

**src/mcp.rs** (being edited by another agent; apply after that lands)

- `ListRobots`: select notes and the devices string.
- `knowledge_get` and `knowledge_save`: accept `session_id` or `robot`, exactly one. No new tools.
- `knowledge_search`: union robot notes, with a `scope` column of `robot` or `session`.
- `catalog`: add kind `devices`.
- `field_query`: left join `device_names` on `source_id` and the device prefix of the field name. Add the device name to `folded` and `tokens`. Return a `device_name` column. Rank raw-name matches above device-name matches.
- Because "turret" now also matches 112 `device_52` fields, return a separate `devices` list of matching devices beside the field rows, so the limit cannot hide them.
- Add "motor" handling: treat it as matching any TalonFX, so "turret motor" works.

**src/main.rs**: `POST /api/robot-notes` with robot_id, expected and body.

**src/web/index.html, logs.js** (session page; there is no robot page)

- Below Team knowledge, a heading "Robot notes" with the text and a button "Edit robot notes" beside it.
- Dialog title "Edit robot notes". Help text: "Shown for every session with meimcounting · Team 2713 · 2026." Buttons "Cancel" and "Save changes".
- On a stale save: "Robot notes changed. Reload the page and add your edit again."
- A closed "Devices" section with columns Device, Name, Sessions. Row example: `device_52 · Turret · 17 of 24`. Empty text: "No device names found. Import the WPILog and Hoot logs from the same match."

**Guides**: `knowledge.md` explains the two scopes, what belongs in robot notes, dating changeable facts, and that limits should be checked in the log. `query.md` adds the `devices` view and says names are matched from the logs. SKILL.md is in flux; one line there.

## 4. Tests

Small WPILog and Hoot fixtures through the existing helpers. The matching rule can be tested on `field_stats` rows inserted directly.

- Equal extremes after ÷2π name the device. Extremes 1% apart do not.
- Two devices with equal counts give no name. A lead of 1 gives no name; a lead of 2 does.
- An idle session (all zeros or tiny values) gives no names.
- `device_12` on two buses keeps two names.
- Session A names device_2 Rotor and session B names it RotorArm: `devices` returns both, with the right first and last session.
- Encoder pairs at 0.01 rotations apart match. At 0.27 they do not.
- Reprocessing and splitting a session rebuild names with no leftovers.
- `find_fields("turret velocity")` returns `/Turret/Velocity` before `device_52_velocity`, and never another robot's device.
- Robot notes: save, stale save refused, over 4 KiB refused, both or neither ID refused, unchanged after moving a session, preserved by backup and restore.
- Saving robot notes leaves `decide` returning Present for existing recordings.
- `list_robots` returns notes and devices.

## 5. Size, risks, dependencies

**Medium.** Robot notes alone are small. Device matching and search are most of the work.

- The live rule used exact leaf names from 2713. Choosing signals by unit and wording for other teams is untested.
- A wrong name would mislead. Show the session count everywhere, and call names "matched from logs" in the guide.
- I did not measure query time or memory. The rule ran across all 2713 sessions in one live query within the 20-second limit. Measure one session's refresh under a memory cap before filling a whole library.
- Overlaps any plan that changes `find_fields` output or ranking. Build that first. This plan needs tuning constants ranked below measured signals, or `/Turret/Position` stays hidden.
- Robot notes and names depend on robot_id, which includes season. A new season starts blank, which suits a new robot.

**Order:** robot notes, then device matching, then search.

**Could not check:** whether names hold for other teams' logs, and why the turret range narrowed in E15 (3).

## 6. Questions for the user

1. Is the device table above right, especially turn motors 11, 14, 17 and 20 and their modules?
2. Which corner is each module, and where does turret zero point? Neither is in the logs as text.
3. Should "Upload to cloud" also send robot notes to the team host? This plan leaves them on the server where they were typed, apart from backups.
4. Was the turret meant to be limited to about ±70° in the E15 (3) build?
