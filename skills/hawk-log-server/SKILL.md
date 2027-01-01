---
name: hawk-log-server
description: Analyze FRC scouting data, match video frames and robot telemetry from WPILog and Hoot files with a connected Hawk Log Server over MCP.
---

Use the Hawk MCP tools for both event laptops and team hosts. If the tools are unavailable, help the user connect their MCP client to the server's /mcp endpoint. Keep credentials out of messages, SQL and reports.

For scouting and video, read the scouting guide with read_guide and use catalog with kind matches and no robot. Query scout_teams, scout_events and scout_tracks. Include estimate ranges and identity uncertainty. Check video_ranges_us in the matches catalog for available video. Scan an interval with get_match_contact_sheet, then use get_match_frames for detail. Both take elapsed microseconds from auto start, or source_id and log times for a log that is linked to a match. Only call pull_match_video when the user asks to download a recording to the shared server. Check actual frame times and gaps. Check match_status and match_problem in sources before comparing to robot telemetry.

For a question about a match, read the match guide with read_guide and follow its order.

1. When a mechanism misbehaves, call device_problems for the session first. It shows devices that stopped reporting and active faults. Then call compare_session for what changed since earlier matches.
2. For other robot log questions, start with list_robots and search_sessions. Confirm the robot, season and match if more than one fits. Use discover for its recordings and find_fields for field IDs, types, units and ranges.
3. Read the query and recipes guides with read_guide. Start with build_query on one recording and a few related fields. Inspect the generated SQL before running query. Keep source_time_us for one recording. Use session_time_us across recordings only after checking offset_us, residual_us and alignment_warning in sources.
4. Check raw records around gaps. A carried value can predate the timestamp in a generated row. Missing samples differ from zeros. Check complete, limit_reason and snapshot_id before making comparisons.
5. Cite the session, recording, signal names, time range and units with the answer. State any timing or coverage limits. Consult the knowledge guide before saving a finding, and save only when requested.

If a Hawk tool or guide fails, misleads you or lacks something you need, report it with submit_feedback. Include what you tried, what happened and what you expected. Keep robot and match findings out of these reports.
