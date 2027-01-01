-- Stable, content-independent identities let independent servers agree on a
-- robot and session before all recordings have arrived.
CREATE TABLE IF NOT EXISTS robots (
    robot_id VARCHAR PRIMARY KEY,
    robot VARCHAR NOT NULL,
    team INTEGER,
    season INTEGER
);
CREATE TABLE IF NOT EXISTS sessions (
    session_id VARCHAR PRIMARY KEY,
    robot_id VARCHAR NOT NULL REFERENCES robots(robot_id),
    session VARCHAR NOT NULL,
    event VARCHAR,
    match_number BIGINT,
    session_date VARCHAR,
    notes VARCHAR NOT NULL DEFAULT ''
);
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS event_code VARCHAR;
CREATE TABLE IF NOT EXISTS knowledge (
    session_id VARCHAR PRIMARY KEY,
    body VARCHAR NOT NULL
);
-- Facts about a robot that its logs can't show. Kept out of session details so
-- an edit never conflicts with an upload.
CREATE TABLE IF NOT EXISTS robot_notes (robot_id VARCHAR PRIMARY KEY, body VARCHAR NOT NULL);
CREATE TABLE IF NOT EXISTS source_files (
    source_id VARCHAR PRIMARY KEY,
    sha256 VARCHAR UNIQUE NOT NULL,
    filename VARCHAR NOT NULL,
    format VARCHAR NOT NULL,
    raw_event VARCHAR,
    match_type BIGINT,
    raw_match_number BIGINT,
    observations BIGINT NOT NULL,
    start_us BIGINT NOT NULL,
    end_us BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS alignments (
    source_id VARCHAR PRIMARY KEY REFERENCES source_files(source_id),
    session_id VARCHAR NOT NULL,
    offset_us BIGINT
);
ALTER TABLE alignments ADD COLUMN IF NOT EXISTS reference_source_id VARCHAR;
ALTER TABLE alignments ADD COLUMN IF NOT EXISTS method VARCHAR;
ALTER TABLE alignments ADD COLUMN IF NOT EXISTS residual_us BIGINT;
ALTER TABLE alignments ADD COLUMN IF NOT EXISTS warning VARCHAR;
CREATE TABLE IF NOT EXISTS import_diagnostics (
    source_id VARCHAR PRIMARY KEY,
    decoder VARCHAR NOT NULL,
    decoder_revision VARCHAR NOT NULL,
    decoded_at TIMESTAMP NOT NULL,
    declarations BIGINT NOT NULL,
    raw_frames BIGINT,
    unsupported_frames BIGINT,
    out_of_order_frames BIGINT,
    recovered_tail BOOLEAN,
    report_json VARCHAR
);
CREATE TABLE IF NOT EXISTS hoot_headers (
    source_id VARCHAR PRIMARY KEY,
    source_label VARCHAR NOT NULL,
    start_epoch_us BIGINT
);
-- Derived once per recording. Session overrides stay in sessions.
DROP TABLE IF EXISTS source_events;
CREATE TABLE IF NOT EXISTS recordings (
    source_id VARCHAR PRIMARY KEY,
    event VARCHAR,
    event_code VARCHAR,
    recorded_us BIGINT -- wall clock, in epoch microseconds, at log time zero
);
-- One row per log. Hoot logs share the result of a WPILog in their session.
-- match_time_us = (source_time_us - match_start_us) * match_rate
CREATE TABLE IF NOT EXISTS match_links (
    source_id VARCHAR PRIMARY KEY,
    match_key VARCHAR, scout_sha256 VARCHAR,
    numbered_key VARCHAR,       -- the match named by the log's event and number
    status VARCHAR NOT NULL,    -- linked, check or not_linked
    problem VARCHAR,
    method VARCHAR,             -- timer, speed or enable_edges
    match_start_us BIGINT, match_rate DOUBLE,
    timer_ticks BIGINT, timer_rejected BIGINT,
    speed_correlation DOUBLE, speed_difference_us BIGINT,
    wall_delta_us BIGINT, error_us BIGINT
);
CREATE OR REPLACE VIEW sources AS
SELECT f.source_id, f.sha256, r.robot, s.session, f.filename, f.format, a.offset_us,
       e.event, e.event_code, f.match_type,
       coalesce(s.match_number, f.raw_match_number) AS match_number,
       f.observations, f.start_us, f.end_us, r.robot_id, s.session_id,
       r.team, r.season, s.session_date,
       coalesce(h.source_label, f.format) AS source_label,
       a.reference_source_id, a.method AS alignment_method, a.residual_us, a.warning AS alignment_warning,
       d.decoder, d.decoder_revision, d.decoded_at::VARCHAR AS decoded_at, d.declarations,
       d.raw_frames, d.unsupported_frames, d.out_of_order_frames, d.recovered_tail,
       e.recorded_us + f.start_us AS recorded_us,
       m.match_key, m.status AS match_status, m.problem AS match_problem, m.method AS match_method,
       m.match_start_us, m.match_rate, m.error_us AS match_error_us
FROM source_files f
LEFT JOIN import_diagnostics d USING(source_id)
LEFT JOIN hoot_headers h USING(source_id)
LEFT JOIN recordings e USING(source_id)
LEFT JOIN match_links m USING(source_id)
JOIN alignments a USING(source_id)
JOIN sessions s USING(session_id)
JOIN robots r USING(robot_id);

-- A declaration belongs to one source. A reused WPILib entry gets a new field_id.
CREATE TABLE IF NOT EXISTS fields (
    field_id VARCHAR PRIMARY KEY, source_id VARCHAR NOT NULL,
    name VARCHAR NOT NULL, declared_type VARCHAR NOT NULL,
    metadata VARCHAR, entry BIGINT, lifecycle BIGINT
);
CREATE SCHEMA IF NOT EXISTS telemetry;
CREATE TABLE IF NOT EXISTS telemetry.samples (
    source_id VARCHAR, field_id VARCHAR, source_sequence BIGINT, source_time_us BIGINT,
    value_boolean BOOLEAN, value_bigint BIGINT, value_float FLOAT, value_double DOUBLE,
    value_varchar VARCHAR, value_blob BLOB, value_boolean_list BOOLEAN[],
    value_bigint_list BIGINT[], value_float_list FLOAT[], value_double_list DOUBLE[],
    value_varchar_list VARCHAR[]
);
-- High-rate Hoot doubles, and the numbers inside WPILog structs, carry one
-- compact field key per update. Keep the public IDs in the dictionary once per channel, not once per sample.
CREATE TABLE IF NOT EXISTS telemetry.double_fields (
    field_key BIGINT PRIMARY KEY, source_id VARCHAR NOT NULL, field_id VARCHAR NOT NULL
);
CREATE TABLE IF NOT EXISTS telemetry.hoot_doubles (
    field_key BIGINT, source_sequence BIGINT, source_time_us BIGINT, value_double DOUBLE
);
-- A key identifies one text value on one Hoot signal. The three integer
-- columns below retain every observation, including identical writes.
CREATE TABLE IF NOT EXISTS telemetry.string_keys (
    string_key BIGINT PRIMARY KEY, source_id VARCHAR NOT NULL,
    field_id VARCHAR NOT NULL, value_varchar VARCHAR NOT NULL
);
CREATE TABLE IF NOT EXISTS telemetry.hoot_strings (
    string_key BIGINT, source_sequence BIGINT, source_time_us BIGINT
);
CREATE OR REPLACE VIEW telemetry.clock_inputs AS
SELECT * FROM telemetry.samples
UNION ALL BY NAME
SELECT k.source_id, k.field_id, t.source_sequence, t.source_time_us, k.value_varchar
FROM telemetry.hoot_strings t JOIN telemetry.string_keys k USING(string_key);

CREATE OR REPLACE VIEW telemetry.all_samples AS
SELECT * FROM telemetry.clock_inputs
UNION ALL BY NAME
SELECT f.source_id, f.field_id, d.source_sequence, d.source_time_us, d.value_double
FROM telemetry.hoot_doubles d JOIN telemetry.double_fields f USING(field_key);

-- One row per observed declaration. Only sample facts are immutable. Joining
-- the live catalog keeps edits and session assignments visible immediately.
CREATE TABLE IF NOT EXISTS telemetry.field_stats (
    source_id VARCHAR NOT NULL, field_id VARCHAR PRIMARY KEY,
    sample_count BIGINT NOT NULL, first_us BIGINT NOT NULL, last_us BIGINT NOT NULL,
    finite_count BIGINT NOT NULL, min_value DOUBLE, max_value DOUBLE, mean_value DOUBLE,
    min_bigint BIGINT, max_bigint BIGINT
);
CREATE OR REPLACE VIEW signal_summaries AS
SELECT s.robot_id, s.robot, s.team, s.season, s.session_id, s.session, s.event,
       s.event_code, s.match_number, s.filename, s.source_label, f.name, f.declared_type,
       -- WPILogs state unit and Hoot logs state units. Other metadata can be any text.
       CASE WHEN json_valid(f.metadata) THEN coalesce(
           json_extract_string(f.metadata, '$.unit'),
           nullif(json_extract_string(f.metadata, '$.units'), '')) END AS unit,
       t.*
FROM telemetry.field_stats t
JOIN fields f USING (source_id, field_id)
JOIN sources s ON t.source_id = s.source_id;

-- When devices stopped reporting and when their faults were active. A scan row
-- without periods means the recording was checked and nothing was found.
CREATE TABLE IF NOT EXISTS telemetry.device_scans (
    source_id VARCHAR PRIMARY KEY, devices BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS telemetry.device_periods (
    source_id VARCHAR NOT NULL,
    device VARCHAR,            -- null means the whole bus or robot
    problem VARCHAR NOT NULL,  -- silent, log_gap, fault, latched, disconnected or brownout
    signal VARCHAR NOT NULL,
    start_us BIGINT NOT NULL, stop_us BIGINT NOT NULL,
    samples BIGINT, auto_us BIGINT NOT NULL, teleop_us BIGINT NOT NULL,
    returned BOOLEAN NOT NULL, restarted BOOLEAN NOT NULL
);
-- The mechanism whose readings match a device in the same session.
CREATE TABLE IF NOT EXISTS telemetry.device_names (
    source_id VARCHAR NOT NULL, device VARCHAR NOT NULL, name VARCHAR NOT NULL,
    PRIMARY KEY (source_id, device)
);
-- A renumbered device has a row for each name.
CREATE OR REPLACE VIEW devices AS
SELECT robot_id, source_label, device, name, count(*) AS recordings,
       min(recorded_us) AS first_recorded_us, max(recorded_us) AS last_recorded_us
FROM telemetry.device_names JOIN sources USING (source_id)
GROUP BY ALL;
-- A short or idle recording can't name every device, so use the nearest one that did.
CREATE OR REPLACE VIEW device_labels AS
SELECT s.source_id, n.device,
       arg_min(n.name, (coalesce(abs(s.recorded_us - o.recorded_us), 9e18), o.source_id)) AS name
FROM telemetry.device_names n JOIN sources o USING (source_id)
JOIN sources s ON s.robot_id=o.robot_id AND s.source_label=o.source_label
GROUP BY s.source_id, n.device;
CREATE OR REPLACE VIEW device_periods AS
SELECT s.robot_id, s.session_id, s.session, s.source_label, l.name AS device_name, p.*,
       p.start_us + s.offset_us AS session_start_us, p.stop_us + s.offset_us AS session_stop_us,
       -- Current and soft limits, and brownouts of a motor's bridge, happen in every match.
       regexp_matches(p.signal, '_(stator_curr_limit|supply_curr_limit|bridge_brownout|'
           || 'forward_soft_limit|reverse_soft_limit|forward_hard_limit|reverse_hard_limit|'
           || 'static_brake_disabled)$') AS routine
FROM telemetry.device_periods p JOIN sources s USING (source_id)
LEFT JOIN device_labels l ON l.source_id=p.source_id AND l.device=p.device;
CREATE OR REPLACE VIEW device_problems AS
SELECT robot_id, session_id, session, source_id, source_label, device, device_name, problem, signal, routine,
       count(*) AS periods, sum(stop_us - start_us)::BIGINT AS total_us,
       max(stop_us - start_us) AS longest_us, sum(auto_us)::BIGINT AS auto_us,
       sum(teleop_us)::BIGINT AS teleop_us, sum(samples)::BIGINT AS samples,
       min(start_us) AS first_us, max(stop_us) AS last_us,
       bool_and(returned) AS returned, bool_or(restarted) AS restarted
FROM device_periods GROUP BY ALL;

-- Names join each compact dictionary before its samples. Joined afterward,
-- a filter on several names can make DuckDB hash the whole recording.
CREATE OR REPLACE VIEW telemetry.named_samples AS
SELECT f.name, f.declared_type, t.*
FROM telemetry.samples t JOIN fields f ON t.field_id = f.field_id
UNION ALL BY NAME
SELECT f.name, f.declared_type, k.source_id, k.field_id, t.source_sequence, t.source_time_us, k.value_varchar
FROM telemetry.hoot_strings t
JOIN (telemetry.string_keys k JOIN fields f ON k.field_id = f.field_id) ON t.string_key = k.string_key
UNION ALL BY NAME
SELECT f.name, f.declared_type, k.source_id, k.field_id, d.source_sequence, d.source_time_us, d.value_double
FROM telemetry.hoot_doubles d
JOIN (telemetry.double_fields k JOIN fields f ON k.field_id = f.field_id) ON d.field_key = k.field_key;

CREATE OR REPLACE VIEW records AS
SELECT s.robot, s.session, s.filename, t.name, t.declared_type,
       t.source_time_us + s.offset_us AS session_time_us, t.* EXCLUDE (name, declared_type),
       s.robot_id, s.session_id, s.event, s.event_code, s.source_label
FROM telemetry.named_samples t
JOIN sources s ON t.source_id = s.source_id;

-- Collapse simultaneous updates first. Only carry mode flags within one file.
-- Endpoints are exclusive, including the last sample at end_us.
CREATE OR REPLACE VIEW periods AS
WITH flags AS (
    SELECT source_id, source_time_us AS t,
        arg_max(CASE WHEN name IN ('/DriverStation/Enabled','DS:enabled')
            THEN value_boolean END, source_sequence) AS enabled,
        arg_max(CASE WHEN name IN ('/DriverStation/Autonomous','DS:autonomous')
            THEN value_boolean END, source_sequence) AS auto
    FROM records
    WHERE name IN ('/DriverStation/Enabled','DS:enabled','/DriverStation/Autonomous','DS:autonomous')
      AND value_boolean IS NOT NULL
    GROUP BY source_id, source_time_us
), states AS (
    SELECT source_id, t,
        CASE WHEN NOT last_value(enabled IGNORE NULLS) OVER w THEN 'disabled'
             WHEN last_value(enabled IGNORE NULLS) OVER w THEN
                 CASE last_value(auto IGNORE NULLS) OVER w
                     WHEN true THEN 'auto' WHEN false THEN 'teleop' END
        END AS mode
    FROM flags WINDOW w AS (PARTITION BY source_id ORDER BY t)
), edges AS (
    SELECT * FROM states
    QUALIFY mode IS DISTINCT FROM lag(mode) OVER (PARTITION BY source_id ORDER BY t)
), spans AS (
    SELECT source_id, mode, t AS start_us,
        coalesce(lead(t) OVER (PARTITION BY source_id ORDER BY t), end_us + 1) AS stop_us
    FROM edges JOIN sources USING (source_id)
)
SELECT * FROM spans WHERE mode IS NOT NULL;
