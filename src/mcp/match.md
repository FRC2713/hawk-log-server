# Review a match

Use the robot log and the video data together. Work in this order, even for a narrow question, then answer it. Replace the capitalised IDs. Always filter `records` by source_id, field_id and time. Report times as seconds after auto start, and say whether each is log or video time.

## 1. Find the recording and its match

```sql
SELECT session, filename, source_id, format, recorded_us, match_key, match_status, match_problem,
       match_start_us, match_rate, match_error_us
FROM sources WHERE robot_id='ROBOT_ID'
ORDER BY recorded_us DESC NULLS LAST, filename LIMIT 15
```

Session names are not in time order, so use recorded_us. match_key comes from the log's clock, not its name. Report match_problem and match_error_us if you relate the log to video:

- `linked`: log and video times agree within match_error_us.
- `check`: read match_problem and say what is in doubt. time_differs without a match_key means this attempt has no video data, often because the match was replayed.
- `not_linked`: a practice log, a robot that was never enabled, or a match with no scouting data.

Then see when it was enabled:

```sql
SELECT p.source_id, mode, p.start_us, p.stop_us,
       round((p.start_us - s.match_start_us) * s.match_rate / 1e6, 1) AS match_from_s,
       round((p.stop_us - s.match_start_us) * s.match_rate / 1e6, 1) AS match_to_s
FROM periods p JOIN sources s USING (source_id)
WHERE source_id IN ('LOG_ID','OLDER_LOG_ID') AND mode <> 'disabled'
ORDER BY source_id, p.start_us
```

A recording with no rows was never enabled, so keep looking. A log that starts in teleop means the robot program restarted, so use both logs of that match. The field's auto lasts about 20 s. A shorter log period means the robot was disabled early. The log may not show why.

## 2. Convert times

Match time is seconds after auto starts on the video. `match_time_us = (source_time_us - match_start_us) * match_rate`. build_query does this with clock set to match. get_match_contact_sheet accepts source_id with log_start_us and log_stop_us, and get_match_frames accepts source_id with log_times_us. All of them work for Hoot logs too.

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

To look at a moment, first call catalog with kind matches and the robot. If video_ranges_us is null for the match, there is no video to read. Otherwise scan the seconds around the moment with get_match_contact_sheet, then use get_match_frames for detail.

## 4. Check faults, builds and earlier matches

Call device_problems with the session ID. It lists devices that stopped reporting and faults that were active, most enabled time first.

- `silent` means the device sent nothing. Lost power, wiring and the CAN bus can all cause it. `restarted` supports a loss of power. Without it the cause is unknown.
- `all` means every device on that bus stopped together, so don't blame one of them.
- A mechanism can stop for reasons that no fault shows. An empty list doesn't clear a device.
- If Hoot logs are missing, motors and encoders were not checked.

Call compare_session with the session ID. It compares each recording with the robot's earlier ones at the event:

- `compared_with` lists those sessions. Travel needs at least 3 of them.
- `build` and `setting` are changes since the previous recording.
- `travel` is a position that had a steady range and now covers under 80% or over 125% of it. A recording cut short also covers less. It misses smaller changes, and ranges that always vary.

These are leads. Before you blame any other signal, compare its range too:

```sql
SELECT session, round(min_value, 3) AS lowest, round(max_value, 3) AS highest, sample_count
FROM signal_summaries
WHERE robot_id='ROBOT_ID' AND event_code='EVENT_CODE' AND name='SIGNAL_NAME'
ORDER BY filename DESC LIMIT 25
```

## 5. Write the answer

- Separate what was measured, what you infer and what is unknown. Say what would settle each unknown.
- A robot recovered only if its tracked position moved. Wheels turning while it stays put is slip.
- Judge shot direction from launches and video. A turret angle that differs from its target does not show where shots went.
- A cause must start before its effect. A new build or a changed range is a lead, not proof.
- Say "new" or "worse" only after checking earlier matches.
- No rows, a reached LIMIT, or `complete: false` does not show that something never happened.
