# Code Guidelines

Prefer performant idiomatic Rust that is easy to read and maintain.

When building UI elements, prefer using pre-built elements part of our framework instead of trying to invent new ones by joining others that don't necessarily belong.

This project has not shipped to anyone, there is no currently active user. Do not retain anything for 'legacy' or backward compatibility reasons. Instead, remove this sort of thing during refactors for cleaner code, easier maintenance, better performance.

## Testing

Prefer small fixtures and focused tests, especially for data analysis and log files. Run affected checks during development; complete required broader checks after review fixes settle.

Reuse successful test evidence from the current work, including subagent runs, when the relevant code, dependencies, features and environment are unchanged. Record the exact command, tested source state, executed test count and result. A summary without supporting output, or a zero-match run, is not passing evidence.

After a fix, rerun checks affected by the changed behavior and its callers. Repeat broader suites only when shared behavior changed, evidence is stale, or coverage is uncertain; state the reason. Do not weaken assertions or omit required acceptance checks to save time.

Use one build/test coordinator per shared Cargo target directory. Avoid overlapping Cargo invocations and rebuilding executables still in use. Use bounded test parallelism for independent fixtures; run timing-sensitive cancellation tests alone.

## Heavy commands

Experimental queries, benchmarks and full test suites can exhaust the machine's memory. Run one at a time under an OS-enforced memory cap, such as a Windows Job Object. If no cap is available, ask before running. DuckDB's `memory_limit` does not cover all allocations, and a timeout does not limit memory.

Start generated or experimental SQL with one source and about 10 columns. Increase one dimension at a time, and only after measuring peak process memory and estimating the next step from it; costs can grow with the square of the column count. Do not generate one aggregate `FILTER` clause per column: DuckDB allocates untracked buffers for every aggregate's inputs for each clause.

After an out-of-memory error or crash, stop and find the cause in the tool output and system logs, then report it. Do not retry or raise limits without approval.

Run experiments against a copy of the library, since CLI queries write history. Set `max_temp_directory_size` and remove the experiment's spill files afterwards.

# UI Writing

Use short, familiar labels that name the user's action or data: "Import logs", "New session", "Session name", "Remove from import". Use sentence case and consistent names across screens.

Put the action beside the item it affects. Show progress where the user is looking, with actual counts when available and a clear phase when the total is unknown. Never invent a percentage.

Keep IDs, ownership rules, decoder details, and storage terminology in details unless the user needs them to make a choice. Error messages should say what happened and what the user can do next. Avoid redundant instructions, stock reassurance, marketing language, and invented labels such as "ready groups" or "session destination".

When generating UI text with Astra or another model, specify the audience, action, and length, give a concrete example, then review the rendered text in context. Prefer direct wording over a growing list of banned words. Guidance: [OpenAI writing style](https://developers.openai.com/api/docs/guides/latest-model?model=gpt-6-astra), [Microsoft UI writing](https://learn.microsoft.com/en-us/windows/apps/design/style/writing-style), [progress indicators](https://www.nngroup.com/articles/progress-indicators/).
