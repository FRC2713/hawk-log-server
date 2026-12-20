# MCP evaluations

From the repository root, build the server and run the reference checks under an OS memory cap. The Windows executable has an .exe suffix.

~~~sh
cargo build --release --locked
python evals/run_evals.py --binary target/release/hawk-log-server
~~~

Each invocation starts a loopback server on a free port, generates a temporary token and uploads four synthetic WPILogs. The fixtures include two robots with a Qual 12 and a practice run that would skew a comparison. The six checks exercise field synonyms, robot and match selection, time below a threshold, enable transitions, comparisons, last known state and missing data. CI runs the reference queries through MCP without calling a model.

## Live agent run

~~~sh
python evals/run_evals.py --binary target/release/hawk-log-server --agent --output target/agent-results
~~~

This also runs the six questions sequentially with Claude Code using your signed-in account and quota. Choose a model with --model. Each question gets an isolated temporary workspace with only the test MCP connection. The runner saves transcripts, scores, tool counts, elapsed time and reported cost to a new output directory. A passing answer requires a successful process, a Hawk tool call and a correct final answer. Call budgets are reported separately. Keep results private. The runner never opens an existing library.
