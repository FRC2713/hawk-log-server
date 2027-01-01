# Review a match

Use the robot log and the video data together. Work in this order, even for a narrow question, then answer it. Replace the capitalised IDs. Always filter `records` by source_id, field_id and time. Report times as seconds after auto start, and say whether each is log or video time.

## 1. Find the recording

```sql
SELECT session, filename, source_id, format, offset_us
FROM sources WHERE robot_id='ROBOT_ID'
ORDER BY regexp_extract(filename, '\d\d-\d\d-\d\d_\d\d-\d\d-\d\d') DESC, filename LIMIT 15
```

Session names are not in time order. Check which of the newest WPILogs were enabled:

```sql
SELECT source_id, mode, start_us, stop_us, round((stop_us - start_us) / 1e6, 1) AS seconds
FROM periods
WHERE source_id IN ('LOG_ID','OLDER_LOG_ID') AND mode <> 'disabled'
ORDER BY source_id, start_us
```

A recording with no rows was never enabled, so keep looking. A replay repeats the match number with a new auto. A log that starts in teleop means the robot program restarted, so use both logs. AUTO_US below is the auto start_us.

## 2. Find its video data

```sql
SELECT round(e.max_value / 1e6 - (e.last_us - AUTO_US) / 1e6
             - CAST(json_extract_string(x.meta_json, '$.tba.time') AS DOUBLE)) AS seconds_apart,
       x.match_key, json_extract(x.meta_json, '$.events_t') AS video_times_s
FROM signal_summaries e CROSS JOIN scouting_exports x JOIN scout_matches m USING (sha256)
WHERE e.source_id='LOG_ID' AND e.name='/SystemStats/EpochTimeMicros'
ORDER BY abs(seconds_apart) LIMIT 3
```

The match is the row within about a minute. If there is none, this attempt has no video data. Say so. If the log has no clock, use its event and number: Q5 is qm5. In an eight-alliance bracket, E1 to E13 are sf1m1 to sf13m1 and E14 to E16 are f1m1 to f1m3. Step 4 must then confirm it.

Compare auto_end minus match_start with the log's auto. A shorter log period means the robot was disabled early. The log may not show why.

## 3. See what the robot did

```sql
WITH moves AS (
  SELECT match_time_us // 1000000 AS video_s, round(avg(speed_mps), 2) AS mean_mps,
         round(arg_min(x_m, match_time_us), 1) AS x_m, round(arg_min(y_m, match_time_us), 1) AS y_m,
         round(avg(CASE WHEN status='d' AND id_ok THEN 1 ELSE 0 END), 2) AS seen
  FROM scout_tracks WHERE match_key='MATCH_KEY' AND team=TEAM_NO AND NOT withheld GROUP BY 1
), shots AS (
  SELECT match_time_us // 1000000 AS video_s, count(*) AS launches,
         count(*) FILTER (target='own_hub') AS at_own_hub
  FROM scout_events WHERE match_key='MATCH_KEY' AND team=TEAM_NO AND NOT withheld GROUP BY 1
)
SELECT * FROM moves LEFT JOIN shots USING (video_s) ORDER BY video_s LIMIT 200
```

Note when it stopped, when it moved again and when it launched. A low `seen` is weak evidence. scout_teams has the fuel estimate and range.

## 4. Line up the clocks

Find a numeric speed signal with find_fields, such as "measured speed". Get its field_id from signal_summaries for LOG_ID.

```sql
WITH video AS (
  SELECT match_time_us // 100000 AS k, avg(speed_mps) AS v FROM scout_tracks
  WHERE match_key='MATCH_KEY' AND team=TEAM_NO AND NOT withheld
    AND match_time_us BETWEEN 0 AND 20000000
  GROUP BY 1
), robot AS (
  SELECT (source_time_us - AUTO_US) // 100000 AS k, avg(value_double) AS r FROM records
  WHERE source_id='LOG_ID' AND field_id='SPEED_ID'
    AND source_time_us BETWEEN AUTO_US - 2000000 AND AUTO_US + 23000000
  GROUP BY 1
)
SELECT lag / 10.0 AS log_minus_video_s, count(*) AS bins, round(corr(v, r), 2) AS fit
FROM video CROSS JOIN range(-20, 31) AS t(lag) JOIN robot ON robot.k = video.k + lag
GROUP BY lag ORDER BY fit DESC LIMIT 5
```

Add log_minus_video_s to a video time to get log time. A fit of 0.8 or more supports the pairing. Below 0.6, recheck the match and don't line up events. Allow 0.3 s of error, and measure each match separately. For Hoot, log seconds are (source_time_us + offset_us - AUTO_US) / 1e6.

To look at a moment, use get_match_frames with video time.

## 5. Check faults, builds and earlier matches

```sql
SELECT name, count(*) AS recordings,
       any_value(source_id) FILTER (session_id='SESSION_ID') AS source_id,
       any_value(field_id) FILTER (session_id='SESSION_ID') AS field_id
FROM signal_summaries
WHERE robot_id='ROBOT_ID' AND event_code='EVENT_CODE'
  AND contains(lower(name), 'fault') AND NOT contains(lower(name), 'sticky') AND max_value > 0
GROUP BY name HAVING bool_or(session_id='SESSION_ID')
ORDER BY recordings, name LIMIT 10
```

Faults seen in few recordings come first. Use the recipes to find when each changed and whether the device went silent. Then compare builds, and the range of any signal you plan to blame:

```sql
SELECT session, name, max(value_varchar) AS value FROM records
WHERE source_id IN ('LOG_ID','OLDER_LOG_ID')
  AND field_id IN (SELECT field_id FROM fields WHERE source_id IN ('LOG_ID','OLDER_LOG_ID')
    AND name IN ('/RealMetadata/GitSHA','/RealMetadata/BuildDate','/RealMetadata/GitDirty'))
  AND source_time_us < 10000000
GROUP BY ALL ORDER BY name, session
```

```sql
SELECT session, round(min_value, 3) AS lowest, round(max_value, 3) AS highest, sample_count
FROM signal_summaries
WHERE robot_id='ROBOT_ID' AND event_code='EVENT_CODE' AND name='SIGNAL_NAME'
ORDER BY filename DESC LIMIT 25
```

## 6. Write the answer

- Separate what was measured, what you infer and what is unknown. Say what would settle each unknown.
- A robot recovered only if its tracked position moved. Wheels turning while it stays put is slip.
- Judge shot direction from launches and video. A turret angle that differs from its target does not show where shots went.
- A cause must start before its effect. A new build or a changed range is a lead, not proof.
- Say "new" or "worse" only after checking earlier matches.
- No rows, a reached LIMIT, or `complete: false` does not show that something never happened.
