# Hawk Scope

Hawk Scope is a desktop app and CLI for FRC teams to explore robot telemetry across matches and practice sessions. Import WPILib `.wpilog` and CTRE `.hoot` recordings, browse fields by robot and session, and use SQL to compare runs. A local library works offline. Teams can also host a shared library and sync their laptops.

## Use the browser-based log server

Run [hawk-log-server](docs/native-server.md) on an event laptop for offline analysis or behind an HTTPS proxy for a team. A fresh local library opens without a token. Each upload row can use automatic naming or a session you choose. The server stores telemetry and metadata in native DuckDB and retains the original logs. It supports team sign-in, clock alignment, concurrent browser and MCP queries, and optional read-only Quack connections. When connected, the laptop can send missing recordings and their details to another log server. Use a new data directory for this workflow. The desktop library and its sync service use a different format.

For the team deployment, follow [Running the Hawk Scope server](deploy/README.md). The Linux release serves the browser console, MCP and laptop uploads through Hawk Suite. Use the [native backup instructions](docs/native-server.md#back-up-and-rebuild) for this server.

## Open the desktop app

**From an application bundle**, keep the whole directory together and launch `hawk-scope.exe` on Windows or `hawk-scope` on Linux and macOS. The adjacent `runtime/` directory contains the database extensions.

**From source**, install Rust via rustup, Python 3.11 or later, Git, CMake, and curl. On Windows x64, install Visual Studio 2022 Build Tools with **Desktop development with C++** and a Windows SDK. On Linux x64, install the native packages listed in the [build workflow](https://github.com/willtoth/hawk-scope/blob/main/.github/workflows/build.yml). On Apple Silicon macOS, install the Xcode command-line tools.

Run these commands from the repository root. The first downloads and builds the pinned database extensions. Cargo uses the Rust version in `rust-toolchain.toml`.

```powershell
python scripts/package_runtime.py
cargo run --locked
```

By default, the app stores its library in your user data directory. Run `hawk-scope --help` to see its default location, or open a specific library with `hawk-scope --library PATH`.

## Import and explore a log

1. Open **Import logs** and choose **Add files**. For a Hoot run recorded across multiple buses, choose **Add Hoot folder** and select the run directory.
2. Choose or create a robot, review the session for each group, and start the import. Hawk Scope keeps a copy of each original in the library.
3. In **Catalog**, select a field and choose **Raw samples**. Review the generated SQL and choose **Run**. Open **History** to revisit a previous query.

### Try the CLI with sample data

After running the source build above, try this Windows PowerShell example from the repository root. It creates a robot in `./target/demo-library` and imports a two-sample Hoot file included in the repo.

```powershell
$hawk = "./target/debug/hawk-scope.exe"
$env:HAWK_SCOPE_RUNTIME = (Resolve-Path ./runtime/windows_amd64).Path
$library = "./target/demo-library"
$robot = (& $hawk --library $library robot create --name "Demo robot" --season 2026 | ConvertFrom-Json).data.robot_id
& $hawk --library $library import --robot $robot --new-session "Practice" ./tests/fixtures/synthetic-two-double.hoot
& $hawk --library $library catalog sessions --robot $robot
```

Discovery returns the names that exist in your library and ready-to-run SQL for its fields. Run the sample query for the first field with recorded values. For this fixture, the query returns `Simulation_x` values of 1 and 2 at 937511 and 968018 microseconds.

```powershell
$names = (& $hawk --library $library names discover --robot $robot | ConvertFrom-Json).data
$field = $names.fields | Where-Object { $_.raw_example } | Select-Object -First 1
& $hawk --library $library query --sql $field.raw_example
```

Use `observations` for individual recorded values, `epochs` for the timestamps in a source, and `signals` to see the latest value of each signal at those timestamps. Filter by session and source when comparing runs. The CLI also accepts SQL from a file with `query --file analysis.sql`. [SQL recipes](skills/hawk-scope/sql-recipes.md)

## Share a desktop library

One machine hosts the shared library. Each laptop can keep a full local copy, import logs offline, and sync later. Query history stays on the machine where the query ran. The examples below assume the packaged `hawk-scope` executable is on your path.

On the host, create a token for the laptop and start the server behind an HTTPS reverse proxy. The token is shown once.

```powershell
hawk-scope --library ./shared-library token create --name "Drive team laptop"
hawk-scope --library ./shared-library serve --listen 127.0.0.1:8750
```

On the laptop, substitute your team's server address and choose an empty directory for the copy. After running sign-in, paste the token and press Enter. Hawk Scope saves it in the OS keychain.

To link a library you already have instead, open it in the desktop app and use **Shared library** in Library details, or run `sync join` on its folder. Linking merges the two libraries by default. Robots with the same team, season and name share logs, even from different events. Name matching ignores case and extra spaces. Identical files are stored once, even if they were renamed. If a log belongs to different robots or sessions, linking stops for review before sending edits. Use `--delete-local` only if you want to discard this library's logs, edits and query history and take the shared copy. Linking can't be undone.

Use `catalog files` to list unique originals and `catalog sources` to see their assignments. The SHA-256 hash connects the two. This development build uses library format 18. Keep older libraries intact and reimport their originals into a new library before linking.

```powershell
hawk-scope sign-in --remote https://scope.example.org
hawk-scope --library ./team-copy sync join --remote https://scope.example.org
hawk-scope --library ./team-copy sync now
```

Open the copy in the desktop app and choose **Sync** to send local changes, download team updates, and review conflicts. From the CLI, use `sync status` for pending edits and `sync problems` for conflicts or refused changes.

### Connect an agent

- **Codex or Claude Code with a local library.** Install the bundled `hawk-scope` skill and point it at the executable and library. It can query telemetry and write offline HTML reports. [Skill setup](skills/hawk-scope/setup.md)
- **Claude Code with a shared server.** Run `/plugin marketplace add willtoth/hawk-scope`, then `/plugin install hawk-scope@hawk-scope`. Set `HAWK_SCOPE_REMOTE` to the server URL and `HAWK_SCOPE_TOKEN` to a personal token.
- **MCP clients.** Connect to `https://YOUR-SERVER/mcp`. For browser sign-in, the host also sets `--public-url` and the Hawk suite sign-in (`--suite-issuer`, `--suite-team`, `--suite-public-key`). The server checks the suite's signed session itself on `/oauth/authorize` and `/tokens`. [Server setup](deploy/README.md) [MCP query guide](skills/hawk-scope/mcp.md)

## Back up and restore a desktop library

Choose a new directory for the backup and another for the restored library. Backups include the managed originals and telemetry. Keep the matching application runtime with long-lived backups.

```powershell
hawk-scope --library ./team-copy backup --destination ./team-backup
hawk-scope --library ./restored-library restore --backup ./team-backup
```

## Development

With the runtime prepared, use a test-name filter for a focused Rust check. For example, this runs the public Hoot integration tests. The build workflow above lists the broader checks.

```powershell
cargo test --locked --no-default-features --test integration hoot::
```

For large imports, use `cargo run --locked --release`. To distribute the optimized Windows app, build it and package it into a new directory. On Linux and macOS, omit `.exe`.

```powershell
cargo build --locked --release
python scripts/package_application.py --binary target/release/hawk-scope.exe --output target/application
```
