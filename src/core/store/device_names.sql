-- Name a session's devices by finding the WPILog mechanism that logged the same readings.
-- AdvantageKit logs the values it reads from Phoenix, so after unit conversion the lowest and
-- highest values are equal, not just close. ?1 is the session ID.
INSERT INTO telemetry.device_names
WITH signals AS (
    SELECT s.source_id, s.format, f.name, t.min_value AS low, t.max_value AS high,
           lower(regexp_extract(f.name, '[^/]+$')) AS leaf,
           lower(coalesce(CASE WHEN json_valid(f.metadata)
               THEN json_extract_string(f.metadata, '$.unit') END, '')) AS unit
    FROM alignments a JOIN source_files s USING (source_id)
    JOIN fields f USING (source_id) JOIN telemetry.field_stats t USING (field_id)
    WHERE a.session_id=?1 AND t.min_value < t.max_value
), devices AS (
    SELECT source_id, part[1] AS device, part[2] AS reading, low, high
    FROM (SELECT *, regexp_extract(name, '^((?:device|cancoder)_\d+)_(motor_voltage|stator_current|'
              || 'supply_current|torque_current|position|rotor_position|velocity)$',
              ['1', '2']) AS found, [found['1'], found['2']] AS part
          FROM signals WHERE format='hoot')
    WHERE part[1] <> ''
), readings AS (
    SELECT regexp_extract(name, '^/(.*)/[^/]+$', 1)
               || CASE WHEN starts_with(leaf, 'drive') THEN '/Drive'
                       WHEN starts_with(leaf, 'turn') THEN '/Turn' ELSE '' END AS mechanism,
           CASE WHEN contains(leaf, 'volt') THEN 'motor_voltage'
                WHEN contains(leaf, 'supply') THEN 'supply_current'
                WHEN contains(leaf, 'torque') THEN 'torque_current'
                WHEN regexp_matches(leaf, 'curr|amps') THEN 'stator_current'
                WHEN contains(leaf, 'absolute') THEN NULL -- every encoder spans a full turn
                WHEN regexp_matches(leaf, 'rotor.*pos') THEN 'rotor_position'
                WHEN contains(leaf, 'pos') THEN 'position'
                WHEN contains(leaf, 'veloc') THEN 'velocity' END AS reading,
           CASE WHEN reading NOT IN ('position', 'rotor_position', 'velocity') THEN 1
                WHEN contains(unit, 'radian') OR contains(leaf, 'rad') THEN 2 * pi()
                WHEN contains(unit, 'degree') OR contains(leaf, 'deg') THEN 360 ELSE 1 END AS turn,
           low / turn AS low, high / turn AS high
    FROM signals
    WHERE format='wpilog' AND reading IS NOT NULL AND regexp_matches(name, '^/.+/')
      -- These hold targets and copies rather than readings.
      AND NOT regexp_matches(name, '^/(RealOutputs|ReplayOutputs|PowerDistribution|SystemStats)/')
), counted AS (
    SELECT mechanism, source_id, device,
           sum((abs(d.low) >= 0.05 AND abs(r.low - d.low) <= 1e-4 * abs(d.low))::INTEGER
             + (abs(d.high) >= 0.05 AND abs(r.high - d.high) <= 1e-4 * abs(d.high))::INTEGER) AS matched
    FROM readings r JOIN devices d USING (reading) GROUP BY ALL
), ranked AS (
    SELECT *, matched - coalesce(lead(matched) OVER best, 0) AS lead_by,
           row_number() OVER best AS place
    FROM counted WINDOW best AS (PARTITION BY mechanism ORDER BY matched DESC)
), named AS (
    -- A group can log its leader's readings again, so the longer name says more.
    SELECT source_id, device, mechanism FROM ranked WHERE place=1 AND lead_by >= 2
    QUALIFY row_number() OVER (PARTITION BY source_id, device
        ORDER BY matched DESC, length(mechanism) DESC, mechanism) = 1
), paired AS (
    -- An encoder follows its motor. Small movements could match any of them.
    SELECT e.source_id, e.device, any_value(n.mechanism) AS mechanism
    FROM devices e JOIN devices m USING (source_id, reading) JOIN named n
      ON n.source_id=m.source_id AND n.device=m.device
    WHERE e.reading='position' AND starts_with(e.device, 'cancoder') AND starts_with(m.device, 'device')
      AND e.high - e.low > 0.25 AND abs(e.low - m.low) < 0.02 AND abs(e.high - m.high) < 0.02
    GROUP BY e.source_id, e.device HAVING count(*) = 1
)
SELECT * FROM named
UNION ALL SELECT * FROM paired ANTI JOIN named USING (source_id, device);
