-- Keep each export intact. Only the newest export feeds the convenience views.
CREATE TABLE IF NOT EXISTS scouting_exports (
    sha256 VARCHAR PRIMARY KEY, match_key VARCHAR NOT NULL, exported_at VARCHAR NOT NULL,
    meta_json VARCHAR NOT NULL, frames_json VARCHAR NOT NULL
);
CREATE OR REPLACE VIEW scout_matches AS
SELECT match_key, sha256, exported_at FROM scouting_exports
QUALIFY row_number() OVER (PARTITION BY match_key ORDER BY exported_at DESC, sha256 DESC)=1;

CREATE TABLE IF NOT EXISTS scouting_teams (
    sha256 VARCHAR, slot VARCHAR, team INTEGER, alliance VARCHAR, withheld BOOLEAN,
    fuel_est DOUBLE, fuel_low DOUBLE, fuel_high DOUBLE, distance_m DOUBLE,
    detected_frac DOUBLE, confidence VARCHAR, summary_json VARCHAR
);
CREATE TABLE IF NOT EXISTS scouting_tracks (
    sha256 VARCHAR, slot VARCHAR, analysis_frame INTEGER, match_time_us BIGINT,
    x_m DOUBLE, y_m DOUBLE, speed_mps DOUBLE, status VARCHAR, id_ok BOOLEAN
);
CREATE TABLE IF NOT EXISTS scouting_events (
    sha256 VARCHAR, event_id INTEGER, slot VARCHAR, analysis_frame INTEGER,
    match_time_us BIGINT, target VARCHAR, confidence DOUBLE, details_json VARCHAR
);
-- The match timer shown on the broadcast, and the frames that anchor the match.
-- Queries read these columns, not the export's JSON.
CREATE TABLE IF NOT EXISTS scouting_clock (
    sha256 VARCHAR, analysis_frame INTEGER, match_time_us BIGINT, shown_s INTEGER
);
CREATE TABLE IF NOT EXISTS scouting_timing (
    sha256 VARCHAR PRIMARY KEY, fps DOUBLE, fps_source VARCHAR,
    match_start INTEGER, auto_end INTEGER, teleop_start INTEGER, match_end INTEGER,
    scheduled_us BIGINT, has_cuts BOOLEAN
);
CREATE OR REPLACE VIEW scout_clock AS SELECT * FROM scout_matches JOIN scouting_clock USING(sha256);
CREATE OR REPLACE VIEW scout_timing AS SELECT * FROM scout_matches JOIN scouting_timing USING(sha256);
CREATE OR REPLACE VIEW scout_teams AS SELECT * FROM scout_matches JOIN scouting_teams USING(sha256);
CREATE OR REPLACE VIEW scout_tracks AS
SELECT m.match_key, t.team, t.withheld, p.* FROM scouting_tracks p
JOIN scout_matches m USING(sha256) JOIN scouting_teams t USING(sha256,slot);
CREATE OR REPLACE VIEW scout_events AS
SELECT m.match_key, t.team, t.withheld, 'launch' AS kind, e.* FROM scouting_events e
JOIN scout_matches m USING(sha256) LEFT JOIN scouting_teams t USING(sha256,slot);
