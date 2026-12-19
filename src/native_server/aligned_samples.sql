WITH chosen AS (
  SELECT session_id, source_id FROM sources
  ORDER BY offset_us IS NULL, robot, session, filename, source_id
  LIMIT 1
)
SELECT robot, session, filename, source_time_us, session_time_us, name,
       value_double, value_bigint, value_boolean, value_varchar
FROM records r JOIN chosen c USING (session_id)
-- Without a clock match, show just one log on its own clock.
WHERE (r.session_time_us IS NOT NULL OR r.source_id = c.source_id)
  AND r.source_sequence < CASE WHEN session_time_us IS NULL THEN 100 ELSE 50 END
ORDER BY session_time_us, source_time_us, r.source_id, source_sequence
LIMIT 100
