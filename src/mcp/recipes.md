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
