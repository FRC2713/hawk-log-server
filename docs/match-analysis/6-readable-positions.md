# 6. Readable positions and other struct values

**Status: built on feat/match-analysis**, in `src/core/store/structs.rs`. Results are in results.md. Changes from the plan:

- The layout parser is in this repo, so wpilog-polars doesn't change and nothing has to be published.
- All members are stored as doubles. Booleans and enums become numbers, as Hoot faults already are. 64-bit integers, text and types with bit fields are left as bytes.
- `telemetry.hoot_doubles` keeps its name. Renaming it would need a migration for the existing library.
- There is no `blob_double` macro or layout table. The recipe covers long arrays.
- `WPILOG_REV` has a "+structs" suffix, so old WPILogs show "Update available" and need one reprocess to get these signals.

## 1. Problem

Struct values are stored as raw bytes in `value_blob` and returned as base64. The chat exported two results (34K and 80K characters) and decoded them in Python (claude2.txt 1922-1943, 2902-2948).

**The brief says the allowlist has no practical way to decode these. That is wrong.** Slicing bytes, reversing them and casting through `BIT` works on the live server today. I decoded `/RealOutputs/TrajectoryFollowing/pose` this way. The rows I compared match the chat's Python output (0.36 s: 4.37, 0.47, 1.57; 2.08 s: 8.2, 1.5, 1.65). It also decoded a `SwerveModuleState[]`. It is awkward SQL, but it can go in the guide now.

What I checked:

- **Import.** `batches.rs::write_wpilog` puts every type not listed in `payload_column` into `value_blob`, including structs and schema text. Nothing parses the schemas.
- **Schemas.** They are in the logs as plain text, for example `Pose2d` = `Translation2d translation;Rotation2d rotation`. In E15 (3) some arrive 16.3 s into the log, so a single forward pass cannot rely on having them up front.
- **Nesting and arrays are normal.** Pose3d contains Rotation3d, which contains Quaternion. Team-defined types appear too: `LaunchSolution` (2713), and `PoseObservation`, `TargetObservation` and `ShootpointParams` (148). These include bool, int32 and enum members, so hard-coded WPILib layouts would miss them.

Struct samples from `signal_summaries` (2713: 22 WPILogs, 148: 28 WPILogs):

| Type | 2713 | 148 | Numbers per value |
|---|---:|---:|---:|
| Rotation2d | 2,401,060 | 3,663,486 | 1 |
| Pose2d | 813,033 | 987,225 | 3 |
| ChassisSpeeds | 514,073 | 993,318 | 3 |
| Translation2d | none | 599,829 | 2 |
| Translation3d | 533,556 | none | 3 |
| Pose3d | 533,553 | none | 7 |
| LaunchSolution | 266,771 | none | 5 |
| TargetObservation | none | 1,090,833 | 2 |
| ShootpointParams | none | 308,075 | 4 |
| SwerveModuleState[] | 794,889 | 1,196,648 | 8 for 4 modules |
| Pose2d[] | 1,390,750 | none | varies |
| Pose3d[] | 1,067,144 | 8,155,116 | varies |
| Rotation2d[] | 1,333,878 | 2,229,422 | varies |
| PoseObservation[] | none | 1,380,077 | varies |

There is no `SwerveSample` in either robot's logs. 2713's `/TrajectoryFollowing/sample` is a Pose2d.

**Other sources.** The Hoot logs contain no pose signals, only `pigeon2_60_yaw`. Both robots publish `/RealOutputs/Odometry/Robot` as Pose2d. 148 also has `/RealOutputs/RoboState/RobotPose`. The video export has `scout_tracks.x_m` and `y_m`, with no heading.

## 2. Recommended design

**Now, docs only:** add the BIT recipe to the guide.

**Then: decode at import into ordinary number signals.** A Pose2d named `/RealOutputs/Odometry/Robot` also produces:

- `/RealOutputs/Odometry/Robot/translation/x`
- `/RealOutputs/Odometry/Robot/translation/y`
- `/RealOutputs/Odometry/Robot/rotation/value`

AdvantageScope uses the same names (`Log.ts`, `putPose`), so teams will recognise them. The original struct and its bytes stay.

These are normal rows in `fields` with a normal `value_double`. So `records`, `signal_summaries`, `find_fields`, `build_query`, the web page and Quack work without changes to the views, builder or allowlist. "heading" already matches "rotation" in the `find_fields` synonyms.

Robot x, y and heading during auto, after the change:

```sql
SELECT round((session_time_us - 137977783) / 1e6, 2) AS auto_s,
       max(CASE WHEN ends_with(name, '/translation/x') THEN value_double END) AS x_m,
       max(CASE WHEN ends_with(name, '/translation/y') THEN value_double END) AS y_m,
       degrees(max(CASE WHEN ends_with(name, '/rotation/value') THEN value_double END)) AS heading_deg
FROM records
WHERE source_id = 'd0d1b5a9c3f99a41f5cdea54ce892f9e'
  AND name IN ('/RealOutputs/Odometry/Robot/translation/x',
               '/RealOutputs/Odometry/Robot/translation/y',
               '/RealOutputs/Odometry/Robot/rotation/value')
  AND session_time_us BETWEEN 137977783 AND 149610303
GROUP BY session_time_us, source_sequence
ORDER BY session_time_us
```

Or pass the three field IDs to `build_query`.

**Arrays.** Expand an array when its longest value in that log holds at most 8 numbers. That covers four swerve modules (`.../Measured/0/speed`, `.../0/angle/value`). Longer arrays stay as bytes and are read with a small SQL macro, `blob_double(value_blob, byte_offset)`, plus a layout table. During auto in E15 (3), the 5-pose zone lists, 6-pose component lists, odometry batches (up to 20) and trajectories (up to 100 poses) all stay as bytes.

**Cost.** Calculated from the table above:

| | 2713 | 148 | Total |
|---|---:|---:|---:|
| Rows from single structs | 13.1M | 14.2M | 27.3M |
| Rows from module-state arrays (at most) | 6.4M | 9.6M | 15.9M |

- That is about 43M rows: 3.6% more than the library's 1,185M observations, or 53% more WPILog rows. Other short arrays could add some.
- They go in the compact doubles table (four 8-byte columns), so about 1.4 GB before compression. I did not measure compressed size or import time.

### Alternatives

| Option | Storage | Existing logs | Client query | Verdict |
|---|---|---|---|---|
| Decode at import into signals | +3.6% rows | Reprocess 50 WPILogs | Same as any number | **Recommended** |
| View that decodes on read | None | Fill in a layout table only | Same, if merged into `records` | Main alternative |
| Rust scalar function | None | None | Needs a layout or offset | Not needed |
| Decode only in `build_query` | None | None | Only helps clients that call it | No. The chat never called it |

**Why not the view:** it adds a fourth branch and another join to `records`, the view behind the chat's out-of-memory error. `signal_summaries` would still need its own decoding pass. It is the better choice if disk space matters more than query cost.

**Rust function:** it would work. duckdb 1.20000.1 is built with `vscalar` and `vscalar-arrow`, and `quack.rs` already registers one. The allowlist rejects unknown names, so its name must be added. The `BIT` macro does the same job without Rust code.

## 3. Changes

**Step 1, no code: `src/mcp/recipes.md`, `src/mcp/query.md`**
- Add "Read a struct value", using the tested expression. For a number starting at byte `o`: `(b[o+8:o+8]||b[o+7:o+7]||...||b[o+1:o+1])::BIT::DOUBLE`. For arrays, use `unnest(range(0, octet_length(b), 8))`.
- Say that schema text is readable with `decode(value_blob)`. Replace this section in step 2.

**Step 2**
- **`wpilog-polars` (separate repo).** It already has a schema parser and layout code in `struct_support`, but only with the `polars` feature, which this project turns off. Make `parser`, `registry` and `types` available without it. Then update the pin in `Cargo.toml` and `WPILOG_REV`. The new revision makes the library show "Update available" on old WPILogs and leaves Hoot logs alone.
- **New `src/core/store/structs.rs`.** Turn a type into a flat list of `{path, byte_offset, kind}`.
  - Register schemas in dependency order. The crate's `register` fails if a nested type is not registered yet.
  - Use checked arithmetic. Cap nesting at 8 levels and single structs at 64 numbers.
  - Match names containing `.schema/struct:`, so NetworkTables copies also work.
  - Skip bit-fields, char fields and uint64 values that do not fit in int64. Store enums as their integer.
- **`batches.rs::write_wpilog`.** The first pass already visits every record. Also collect schema text and the longest payload per declaration there. In the second pass, read numbers from each struct payload.
  - Doubles and floats go through the `Doubles` writer. Bool and integer values go through `Samples`.
  - Keep the parent's `source_sequence` and time.
  - Field ID: `derived_id(["field", source, declaration index, path])`.
  - Do not count these rows in `Stats`, so `observations` still means recorded samples.
  - If a payload has the wrong size, a schema is missing, or a type has two different definitions, keep only the bytes. Do not fail the import.
- **`schema.sql`.**
  - Rename `telemetry.hoot_doubles` to `telemetry.doubles`, since both formats now use it.
  - Add `struct_layouts(source_id, declared_type, path, byte_offset, value_type, struct_size)`.
  - Add the `blob_double` macro.
- **`store.rs::reprocess`.** Delete doubles and layouts for both formats. Today the doubles deletes run only for Hoot files.
- **`fields.metadata` for the new signals.** Store the parent field ID and struct type. Add units for standard WPILib types only (m, rad, m/s, rad/s). Schemas carry no units, so this is the one small hard-coded table. Leave team types without units.
- **`query.rs`.** Add `blob_double` to `FUNCTIONS`.
- **Guides.** Explain the names, radians, and that an average heading is wrong across the +/-180 degree wrap.

This does not touch the files the contact-sheet work is editing. A one-line hint in `mcp.rs` or SKILL.md can wait for that work.

## 4. Tests

Small generated WPILogs, using the existing `metadata_fixture` helper:

1. Pose2d with schemas: exact x, y and rotation values, names, sequence and time. The parent bytes are unchanged.
2. Schemas after the first sample and in reverse dependency order: same result.
3. A team type with double, nested Rotation2d, bool, int32 and enum: each value lands in the right typed column.
4. `SwerveModuleState[]`: four modules expand. An empty value adds no rows. Nine Rotation2d values stay as bytes, and `blob_double` reads the ninth.
5. Missing schema, short payload, recursive type, huge array length: import succeeds with bytes only.
6. `observations` does not change. `signal_summaries` gives the right min and max for x.
7. Reprocessing twice leaves the same row counts and field IDs.
8. `build_query` with x, y and heading runs and returns matching rows.
9. `validate` accepts `blob_double(...)` and still rejects `main.blob_double(...)`.

Before reprocessing the library, import one 148 log into a copy under a memory cap. Record database growth, import time and peak memory.

## 5. Size, risks, dependencies

**Size:** step 1 small, step 2 medium.

**Risks**
- Import has a 120-second limit, and the extra time is unmeasured. The largest 148 log has 3.27M samples.
- More names per log, which makes full field dumps longer. This depends on the plan that improves `find_fields`.
- Queries that count all `records` rows will include decoded values.
- An array whose length varies may be expanded in one log and not in another.
- Pose3d gives a quaternion, not a heading. The guide needs a yaw formula.

**Dependencies:** a change in `wpilog-polars`. Coordinate `schema.sql` and `records` changes with the memory plan. Any plan that saves example queries should use the new names.

**Not checked:** I ran no Cargo or local DuckDB. The x, y and heading query above cannot run until step 2 is built. The `BIT` cast was tested only on the live server's older build. The macro, the compressed size and the view's query cost are untested. I read schemas in one log per robot, not all 50.

## 6. Questions for the user

1. Is up to about 1.4 GB more disk (before compression) acceptable for the current library?
2. Is it all right to reprocess all 50 WPILogs once, after a trial on a copy?
3. Should swerve module states be expanded? Leaving them out cuts the added rows by about a third.
