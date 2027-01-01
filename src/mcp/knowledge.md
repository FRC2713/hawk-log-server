# Session knowledge and robot notes

Session knowledge is about one session. Robot notes are about the robot in every session, and list_robots returns them. They hold what the logs can't show, such as where a mechanism's zero points, which corner Module 0 is at, or a known fault. Put a date beside anything that can change, and check limits in the log before relying on a note. Device names come from the logs, so don't save them.

The steps below are the same for both. Use `robot` instead of `session_id` for robot notes, which are limited to 4 KiB.

Each session has one shared body of text. Search by robot, season or literal text using `knowledge_search`. Use `knowledge_get` with the session_id to read its current body, including an empty one. If the query returns no row, verify the session ID.

Only use `knowledge_save` when the user asks. Supply the same session_id, the exact previous body in `expected`, and the complete replacement in `body` (up to 64 KiB). Preserve unrelated information. Cite source filenames, relevant fields, timestamps, units and any assumptions. Avoid private credentials. An empty replacement clears the text.

A conflict means another edit intervened. Read the latest text, compare it with the intended change and resolve discrepancies before retrying. If a save response is lost, check the current body before repeating it.
