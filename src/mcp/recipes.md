# Example queries

Replace SOURCE and FIELD with IDs from the selected recording. Check the field type before choosing a value column. The raw SQL examples use doubles. The builder chooses typed columns automatically.

## Find declarations

```sql
SELECT field_id, name, declared_type
FROM fields
WHERE source_id = 'SOURCE'
ORDER BY starts_with(name, '/.schema/') OR starts_with(name, '.schema/') OR declared_type = 'structschema', name, field_id
LIMIT 50
```

## Inspect individual samples

```sql
SELECT source_time_us, session_time_us, source_sequence, value_double
FROM records
WHERE source_id = 'SOURCE' AND field_id = 'FIELD'
ORDER BY source_time_us, source_sequence
LIMIT 20
```

## Summarize each enabled period

```sql
SELECT p.mode, p.start_us, p.stop_us, count(r.value_double) AS readings,
       min(r.value_double) AS lowest, max(r.value_double) AS highest
FROM periods p
LEFT JOIN records r ON r.source_id = p.source_id AND r.field_id = 'FIELD'
 AND r.source_time_us >= p.start_us AND r.source_time_us < p.stop_us
WHERE p.source_id = 'SOURCE' AND p.mode IN ('auto', 'teleop')
GROUP BY p.mode, p.start_us, p.stop_us
ORDER BY p.start_us
```

## Estimate seconds above a threshold

Assume each reading holds until the next reading. This excludes any time after the last observation. Review gaps before using the estimate.

```sql
WITH samples AS (
    SELECT source_time_us AS t, arg_max(value_double, source_sequence) AS v
    FROM records
    WHERE source_id = 'SOURCE' AND field_id = 'FIELD'
    GROUP BY source_time_us
), spans AS (
    SELECT v, lead(t) OVER (ORDER BY t) - t AS duration_us
    FROM samples
)
SELECT sum(CASE WHEN v > 10 THEN duration_us ELSE 0 END) / 1000000.0 AS seconds
FROM spans
```

## Find when a value changed

OFFSET_US is offset_us from sources, or 0 for the reference log. START_US and STOP_US are session times.

```sql
WITH samples AS (
    SELECT source_time_us, source_sequence, value_double AS v,
           lag(value_double) OVER (ORDER BY source_time_us, source_sequence) AS previous
    FROM records
    WHERE source_id = 'SOURCE' AND field_id = 'FIELD'
      AND source_time_us BETWEEN START_US - OFFSET_US AND STOP_US - OFFSET_US
)
SELECT round((source_time_us + OFFSET_US - START_US) / 1e6, 2) AS seconds, v
FROM samples WHERE v IS DISTINCT FROM previous
ORDER BY source_time_us, source_sequence LIMIT 200
```

## Find when a device went silent

Use a signal sent at a fixed rate, such as a Hoot motor's supply voltage. WPILogs often record only changes, so gaps there are normal. Check another device on the same bus before blaming one device.

```sql
WITH samples AS (
    SELECT source_time_us AS t, value_double AS last_value,
           lead(source_time_us) OVER (ORDER BY source_time_us, source_sequence) AS next_t
    FROM records
    WHERE source_id = 'SOURCE' AND field_id = 'FIELD'
      AND source_time_us BETWEEN START_US - OFFSET_US AND STOP_US - OFFSET_US
)
SELECT round((t + OFFSET_US - START_US) / 1e6, 2) AS silent_from_s,
       round((next_t - t) / 1e6, 2) AS seconds, last_value
FROM samples WHERE next_t - t > 500000
ORDER BY seconds DESC LIMIT 10
```

## Read a long struct array

Single structs, and arrays of up to 8 numbers, already have a signal for each number. Search for the struct's name with find_fields. Longer arrays, such as trajectories, are bytes in value_blob. Each double takes 8 bytes, low byte first. This reads every double in a value. In a Pose2d[], positions 0, 1 and 2 are the first pose's x, y and heading, and 3 starts the next pose.

```sql
SELECT source_time_us, o // 8 AS position,
       (b[o+8:o+8] || b[o+7:o+7] || b[o+6:o+6] || b[o+5:o+5] ||
        b[o+4:o+4] || b[o+3:o+3] || b[o+2:o+2] || b[o+1:o+1])::BIT::DOUBLE AS value
FROM (
    SELECT source_time_us, source_sequence, value_blob AS b FROM records
    WHERE source_id = 'SOURCE' AND field_id = 'FIELD'
      AND source_time_us BETWEEN START_US AND STOP_US
), unnest(range(0, octet_length(b), 8)) AS bytes(o)
ORDER BY source_time_us, source_sequence, o LIMIT 300
```

Field names containing .schema/struct: describe each type. Read one with `decode(value_blob)`. Types with booleans, integers or enums need their own byte positions.

## Compare fields from one or more logs

Use `discover` to choose a recording. Look for all requested fields in that one file first. If a comparison needs a second recording, check which logs have a shared clock.

```sql
SELECT filename, source_id, offset_us IS NOT NULL AS aligned
FROM sources
WHERE session_id = (SELECT session_id FROM sources WHERE source_id = 'SOURCE')
ORDER BY filename, source_id
```

Run the declarations query for each log. Filter by the exact raw name if necessary. For example, to estimate power at each current sample, call `build_query` with the current field ID first and the voltage field ID second.

```json
{"field_ids":["CURRENT_ID","VOLTAGE_ID"],"timestamps":"first"}
```

Run the returned SQL with `query` to inspect 100 rows. For a full summary keep the generated CTEs and replace the last SELECT, ORDER BY and LIMIT together. Use the returned column names. This example assumes current in amps and voltage in volts. It uses the most recent voltage at each current reading. Check voltage coverage and gaps in the raw samples before interpreting it.

```sql
SELECT count(*) AS current_ticks,
       count("Voltage") AS paired,
       avg("Current" * "Voltage") AS mean_watts
FROM readings
```

When you deliberately compare two aligned recordings in the same session, use `{"field_ids":["A_ID","B_ID"],"allow_multiple_sources":true}`. Each field stays bound to its own recording. For a trace of every selected update with gaps in a single recording, use `{"field_ids":["A_ID","B_ID"],"timestamps":"any","carry":false}`. Change to `"first"` to keep only A's timestamps. If clocks are aligned but sample times rarely coincide, inspect both streams before deciding whether carrying makes sense. Use the generated session time directly. A shared clock does not guarantee overlapping data.

For separate matches, build each session independently and compare summaries. Do not combine their timestamps. Game periods are in the source clock of the recording that supplied the flags.
