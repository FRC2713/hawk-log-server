# Session knowledge

Each session has one shared body of text. Search by robot, season or literal text using `knowledge_search`. Use `knowledge_get` with the session_id to read its current body, including an empty one. If the query returns no row, verify the session ID.

Only use `knowledge_save` when the user asks. Supply the same session_id, the exact previous body in `expected`, and the complete replacement in `body` (up to 64 KiB). Preserve unrelated information. Cite source filenames, relevant fields, timestamps, units and any assumptions. Avoid private credentials. An empty replacement clears the text.

A conflict means another edit intervened. Read the latest text, compare it with the intended change and resolve discrepancies before retrying. If a save response is lost, check the current body before repeating it.
