-- Benchmark prototype. Check for one double declaration per name and source first.
-- An anchor update at t sees all updates at t. Carry the companion only within a file.
CREATE TEMP MACRO paired_doubles(source_ids, anchor_name, companion_name) AS TABLE
WITH ticks AS (
    SELECT source_id, source_time_us AS t,
           arg_max(value_double, CASE WHEN name = anchor_name THEN source_sequence END) AS x,
           arg_max(value_double, CASE WHEN name = companion_name THEN source_sequence END) AS y
    FROM records
    WHERE source_id IN source_ids AND name IN (anchor_name, companion_name)
      AND declared_type = 'double'
    GROUP BY source_id, source_time_us
)
SELECT source_id, t, x,
       last_value(y IGNORE NULLS) OVER w AS y,
       last_value(CASE WHEN y IS NOT NULL THEN t END IGNORE NULLS) OVER w AS y_time_us
FROM ticks
WINDOW w AS (PARTITION BY source_id ORDER BY t)
QUALIFY x IS NOT NULL
