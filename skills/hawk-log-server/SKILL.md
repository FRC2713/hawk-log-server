---
name: hawk-log-server
description: Analyze FRC robot telemetry from WPILog and Hoot files with a connected Hawk Log Server over MCP.
---

Use the Hawk MCP tools for both event laptops and team hosts. If the tools are unavailable, help the user connect their MCP client to the server's /mcp endpoint. Keep credentials out of messages, SQL and reports.

1. Start with list_robots and search_sessions. Confirm the robot, season and match if more than one fits. Use catalog and find_fields to check source, field type, units and sample counts.
2. Read the query and recipes guides with read_guide. Start with build_query on one recording and a few related fields. Inspect the generated SQL before running query. Keep source_time_us for one recording. Use session_time_us across recordings only after checking alignment and residuals with preview_alignment.
3. Check raw records around gaps. A carried value can predate the timestamp in a generated row. Missing samples differ from zeros. Check complete, limit_reason and snapshot_id before making comparisons.
4. Cite the session, recording, signal names, time range and units with the answer. State any timing or coverage limits. Consult the knowledge guide before saving a finding, and save only when requested.
