-- Compare a session's recordings with the same robot's earlier ones from the event and logger.
-- {session} is a literal. {builds} is a list of literal field IDs, so only those samples are read.
WITH powered AS (
    -- An unpowered recording has no travel. Hoot logs have no enabled periods.
    SELECT source_id FROM periods WHERE mode <> 'disabled'
    UNION SELECT source_id FROM signal_summaries
    WHERE regexp_matches(name, '^device_\d+_motor_voltage$') AND max_value - min_value > 4
), target AS (
    SELECT source_id, source_label, robot_id, event_code, recorded_us,
           source_id IN (FROM powered) AS powered
    FROM sources WHERE session_id={session}
), earlier AS (
    SELECT t.source_id AS target, s.source_id, s.session,
           row_number() OVER (PARTITION BY t.source_id ORDER BY s.recorded_us DESC, s.source_id) AS back
    FROM target t JOIN sources s ON s.robot_id=t.robot_id AND s.source_label=t.source_label
      AND s.event_code=t.event_code AND s.recorded_us < t.recorded_us
    WHERE t.powered AND s.source_id IN (FROM powered)
), travel AS (
    -- Positions that covered the same range in every earlier recording. Wheels and rollers don't.
    SELECT x.source_id, x.field_id, x.name, x.declared_type, x.min_value AS low, x.max_value AS high,
           high - low AS span
    FROM signal_summaries x
    WHERE x.max_value > x.min_value
      AND regexp_matches(lower(regexp_extract(x.name, '[^/]+$')), '^(device|cancoder)_\d+_position$|^[^_]*pos[^_]*$')
      AND NOT regexp_matches(lower(x.name), 'absolute|rotor[^/]*$')
), ranges AS (
    SELECT e.target, any_value(n.field_id) AS field_id, n.name, any_value(n.low) AS low,
           any_value(n.high) AS high, any_value(n.span) AS span, min(b.low) AS low_before,
           max(b.high) AS high_before, min(b.span) AS shortest, max(b.span) AS longest, count(*) AS recordings
    FROM earlier e JOIN travel b ON b.source_id=e.source_id
    JOIN travel n ON n.source_id=e.target AND n.name=b.name AND n.declared_type=b.declared_type
    GROUP BY e.target, n.name
    HAVING recordings >= 3 AND longest < 1.25 * shortest
       AND (any_value(n.span) < 0.8 * shortest OR any_value(n.span) > 1.25 * longest)
), settings AS (
    SELECT n.source_id AS target, n.field_id, n.name, b.min_value AS before, n.min_value AS now
    FROM earlier e JOIN signal_summaries b ON b.source_id=e.source_id AND e.back=1
    JOIN signal_summaries n ON n.source_id=e.target AND n.name=b.name AND n.declared_type=b.declared_type
    WHERE n.min_value=n.max_value AND b.min_value=b.max_value AND n.min_value <> b.min_value
      AND NOT regexp_matches(lower(n.name), 'fault|^/(systemstats|driverstation|powerdistribution|realoutputs|replayoutputs)/')
), builds AS (
    SELECT source_id, name, any_value(field_id) AS field_id, max(value_varchar) AS value
    FROM records WHERE field_id IN ({builds}) AND source_time_us < 10000000 GROUP BY source_id, name
), changes AS (
    SELECT 0 AS part, 0 AS size, source_id AS target, 'compared_with' AS change, NULL AS field_id,
           NULL AS name, NULL AS device,
           CASE WHEN powered THEN (SELECT string_agg(session, ', ' ORDER BY back) FROM earlier
                                   WHERE target=t.source_id) END AS before,
           CASE WHEN powered THEN NULL ELSE 'never enabled' END AS now,
           (SELECT count(*) FROM earlier WHERE target=t.source_id) AS recordings
    FROM target t
    UNION ALL
    SELECT 1, 0, e.target, 'build', n.field_id, n.name, NULL, b.value, n.value, 1
    FROM earlier e JOIN builds b ON b.source_id=e.source_id AND e.back=1
    JOIN builds n ON n.source_id=e.target AND n.name=b.name WHERE n.value IS DISTINCT FROM b.value
    UNION ALL
    SELECT 2, 0, target, 'setting', field_id, name, NULL, before::VARCHAR, now::VARCHAR, 1 FROM settings
    UNION ALL
    SELECT 3, greatest(shortest / span, span / longest), target, 'travel', field_id, name,
           regexp_extract(name, '^[a-z]+_\d+'), concat(round(low_before, 3), ' to ', round(high_before, 3)),
           concat(round(low, 3), ' to ', round(high, 3)), recordings
    FROM ranges
)
SELECT change, t.source_label, c.name, l.name AS device_name, c.before, c.now, c.recordings,
       c.field_id, t.source_id
FROM changes c JOIN target t ON t.source_id=c.target
LEFT JOIN device_labels l ON l.source_id=c.target AND l.device=c.device
ORDER BY part, size DESC, source_label, c.name
