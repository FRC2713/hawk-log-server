# Decisions

Decisions that the code and the other docs don't explain, with the reason for each.
Add new entries at the top of their section. When a decision changes, mark the old
entry superseded and say what replaced it; don't rewrite it. Rules the code enforces
belong in tests, not here.

## Sharing and agent access

- **2026-12-16: The suite deploys the Linode's end of the WireGuard link.** Its
  `hawk-scope-link` container listens on UDP 51820 and forwards only TCP 8750 to
  `10.88.0.2`. It runs the third-party `procustodibus/wireguard` image, pinned by
  digest, with a config the suite's Deploy writes from one secret and one
  variable. Here, `hawk-scope-link` makes both ends' keys, writes
  the config, dials `scope.<domain>` and prints the two values. Why: the Linode
  needs no WireGuard install or sudo, since the suite's deploy user runs only
  Docker, and changing keys or the Linode's address is a settings change and a
  Deploy. A prebuilt image means no image to build and pin before the first
  Deploy; its `wg-quick` is upstream's, and it runs with only `NET_ADMIN` inside
  its own network namespace. Rejected: putting the Linode on the personal
  tailnet, which is simpler but joins a public server to it; building our own
  image, which added a workflow and a manual pin for six lines of setup.
- **2026-12-15: Link populated libraries by file content.** A file's SHA-256
  identifies the original across computers. Assignments carry robot, recording
  and import provenance. Team, season and normalized name identify a robot
  during initial linking because two computers may have covered different events.
  An overlap in files checks the assignments and can connect independently
  created sessions. Repeated practice names alone do not establish identity.
  After linking, the server's IDs are canonical. Replaces the empty-server
  restriction from 2026-12-07.

- **2026-12-12: The server installs its own releases from GitHub.** Each push to
  main publishes the release `server-<commit>` (archive and `SHA256SUMS`), marked
  latest; GitHub keeps the newest 20. On the container, `hawk-scope-update
  [commit]` downloads one, checks it and installs it. Why: nothing has to reach
  into the home network to deploy, so Actions holds no deploy key and the Linode's
  WireGuard link carries only Caddy's traffic. The build stays on a standard
  GitHub-hosted runner, which is free for public repositories; a self-hosted
  runner on Proxmox would run workflow code from a public repository at home.
  Replaces: hawk_suite deploys the server (2026-12-06).
- **2026-12-07 (superseded 2026-12-15): An existing library links by sending its edits, only to an empty
  shared library.** Every edit is already in the library's operation log, so linking
  marks those edits waiting and pushes them; the first pull then replaces every shared
  table with the server's version. Linking into a shared library that has data is
  refused unless the person deletes their own library's data first. Nothing ever
  clears the shared library. Why: two libraries' robots, sessions and names can't be
  merged without a review screen for duplicates, and a team links one library
  first, then everyone else joins it.
- **2026-12-03: The server runs at home and checks the suite session itself.** It runs
  in a Proxmox LXC as a systemd service from a release archive, not in the suite's
  Docker stack: the suite's 2 GB Linode can't hold 2 GB queries. Caddy on the Linode
  reaches it over a WireGuard link the container dials out to, which accepts only
  port 8750. Rejected: a separate tailnet, which needs a second Tailscale identity
  or a paid plan, and tailcat, which is new and relays through rate-limited public
  servers by default. Because Caddy is on another machine, the server doesn't trust identity
  headers; it verifies the gateway's RS-signed `AUTHP_ACCESS_TOKEN` cookie (issuer,
  `hawk-suite` audience, workspace, `suite/member` role) with the suite's public key.
  Replaces: `serve --sign-in-header`.
- **2026-12-06 (superseded 2026-12-12): hawk_suite deploys the server.** Each push to main publishes an
  image holding only the server archive, tagged `sha-<commit>` after its smoke test.
  The suite pins it like its apps, and Deploy hands it to the container over
  WireGuard through an SSH key that can run only `hawk-scope-receive`. Deploy checks
  the container in preflight, so it changes nothing when home is offline. Why: one
  reviewed release path for everything the gateway fronts. Replaces: tagged GitHub
  releases.
- **2026-12-03: Backups store each original once.** Nightly snapshots hold the
  catalog tables; log files go to a shared `originals/` area because they are
  content-addressed and never change. Why: a full copy of a season of logs every
  night would take hours over a home uplink. An R2 lifecycle rule expires snapshots
  after 30 days; originals stay. rclone doesn't encrypt them, which keeps setup to one
  R2 key and lets the lifecycle rule match the `snapshots/` prefix.

- **2026-11-23: A copy belongs to one server; no named remotes.** `sync join` stores
  the server address with the copy, and push and pull always use it. Tokens sit in
  the OS keychain keyed by that address. Why: a copy holds one shared library's IDs
  and cursor, so pushing it to another server could only fail or mix libraries;
  named profiles would add a choice with one right answer.
- **2026-11-23: Access lives beside the catalog, not in it.** Personal tokens, OAuth
  clients and OAuth tokens are in `access.sqlite` in the library folder, never synced.
  Why: MCP clients refresh hourly, and a DuckLake write would wait behind an import's
  writer lock and add a snapshot to the change feed. Replaces: the catalog token
  table in "The server is part of the application" below.
- **2026-11-23: The server is its own OAuth authorization server.** Clients register
  openly (RFC 7591) and use PKCE S256; codes last five minutes and are single use.
  Access tokens last an hour; refresh tokens last 30 days and rotate, and reusing a
  spent one revokes that client's tokens for that person. Codes and consent pages
  live in memory, so a restart only means signing in again. The sign-in header is
  read only on `/oauth/authorize` and `/tokens`; the proxy must strip it from
  requests. Why: claude.ai connectors need OAuth 2.1, and a separate identity
  provider would be one more service to run for a small team.
- **2026-11-23: `/mcp` is stateless and answers with JSON.** No sessions or event
  streams; each POST is one JSON-RPC message. Tools return the CLI envelope, and the
  guidance is the skill's own documents (`mcp.md` plus the query, knowledge and
  history guides). Queries default to 1,000 rows and 1 MiB, at most 10,000 and 4 MiB,
  because results go into the agent's context. Why: no long-running work needs
  streaming, and stateless requests survive restarts and proxies.
- **2026-11-23: Remote helpers take the token only from the environment.** The skill's
  `--remote` mode reads `HAWK_SCOPE_TOKEN`, never writes it to evidence, and refuses
  plain http except on this computer. Imports stay in the app or a synced copy.
- **2026-11-23: The server is part of the application.** `serve` runs axum on loopback
  in the same binary and library code, behind a TLS proxy. Copies use a blocking ureq
  client. Change sets are directories of Parquet files downloaded one file at a time,
  so a copy skips originals it already has. Personal tokens are stored only as hashes
  in a catalog table that never syncs. A verified token is trusted for a minute, so
  revocation takes up to a minute on a running server. Why: one implementation of the
  query limits, replay and change sets, and no archive format to maintain. Tokens: superseded by "Access lives beside the catalog" above.
- **2026-11-23: Copies rewind their own edits, then take the server's rows.** A copy's
  shared catalog tables equal the server's at its last pull. Before the next pull, it
  undoes its local edits with DuckLake time travel and the change feed, then applies the
  server's net row changes. The pull also brings the telemetry of each changed source
  as Parquet, and the original log. Edits the server refused stay listed as conflicts;
  their local effect is gone after the pull. Publication bookkeeping, history and
  operations stay local, and views are rebuilt. Why: the server's names, raw column
  order and sequence numbers depend on import order, so replaying edits on each copy
  would drift. Pulling Parquet gives exact rows without decoding again.
- **2026-11-23: Content-derived identities.** A source is a hash of its robot, SHA-256
  and length. A session or recording that an import creates for itself is a hash of
  that source. A field is a hash of its source and declaration order, and a new note a
  hash of its operation ID. Robots, signals and explicitly created sessions keep random
  IDs, which travel with the edit. Why: two copies that import the same log offline
  must agree, and pushed mappings refer to field IDs.
- **2026-11-23: Replayed edits check content, not the local revision.** Alignment edits
  checked this library's catalog revision, which another library never shares. A
  replayed reference choice now needs the session's reference to be unchanged. A
  replayed alignment candidate is derived again from its inputs and applies only with
  the same placement and offset. A replayed practice edit needs the name and tags the
  editor saw. Signal, name and knowledge edits already carried their own revisions.
- **2026-11-23: Sync original logs and edit operations, not catalog files.** Each library
  rebuilds telemetry from byte-identical originals, addressed by SHA-256. Knowledge,
  mapping, alignment, practice and name edits travel as operations with an
  `operation_id` and an expected revision, and carry their robot, session, recording and
  source IDs. A stale revision is refused and shown as a conflict, never merged
  automatically. Query history stays local. Why: catalog and Parquet paths are partly
  absolute, WAL needs a checkpoint before copying, and IDs would collide.
- **2026-11-23: One Hawk Scope server owns the shared library.** `hawk-scope serve` runs
  a normal library (SQLite catalog, WAL) as the only writer. It serves the CLI's commands
  over HTTP with the same envelope and query limits, accepts original uploads, and
  publishes a change feed for replicas. Queries run on the server, and on each analyst's
  full local replica, which keeps offline work. Rejected for now: DuckLake with a
  PostgreSQL catalog, because two clients both committed the same source (2026-11-10).
  Also rejected: Quack on Demand, which is PostgreSQL-only, runs on the JVM and is at
  0.x with breaking upgrades about weekly; it can expose the lake later if plain DuckDB
  clients need to attach. MotherDuck's generic MCP was rejected because it lacks
  discovery, contract rules and limits.
- **2026-11-23: Agents reach shared data three ways.** The skill calls the local CLI,
  which is best and works offline. The plugin's skill has a remote mode that uses only
  the Python standard library. A remote MCP route on the same server needs nothing
  installed. No separate MCP process exists. The MCP instructions and the skill docs
  come from one source. Why: users should not have to install an MCP. bigdata showed
  that targeted inspection, recipes and evals with a command budget matter more than
  the transport.
- **2026-11-23: Caddy and caddy-security keep the Slack sign-in; Hawk Scope issues
  tokens.** Only `/oauth/authorize` and the token page sit behind caddy-security.
  Discovery metadata, client registration, the token endpoint, `/mcp` and `/v1` check
  Hawk Scope bearer tokens. Why: claude.ai connectors need OAuth 2.1 with PKCE and
  protected-resource metadata, which a cookie portal can't provide. The authorize step
  is the only one that runs in the user's browser.

## Data and alignment

- **2026-11-23: Equal values meet in the cross-source query.** When several sources log
  a signal at the same session time, equal values give that value and different values
  give null. Why: two Hoot logs written on one clock share bus fields; in E11 all 14,617
  roboRIO `RobotEnable` samples share a microsecond with an equal CANivore sample, so a
  signal mapped to both was null at all but 172 of 22,443 WPILog epochs. Replaces:
  every equal-time pair gave null.
- **2026-11-22: Measured alignment.** Anchors take the smallest wall-clock delay; drift
  above 100 ms refuses them. Enable transitions match within 100 ms at a unique offset,
  using the bus `RobotEnable` before per-device enable strings. Why: real anchors run
  late by up to 2.65 s in startup loops but drift only 3–6 ms afterwards; exact equality
  never accepted a real log. Per-device enables flip up to 8 times for 4 real events.
- **2026-11-22: One clock per source file.** Replaces continuity segments, which started
  a new segment at any earlier timestamp. Why: Hoot logs store frames late, so the full
  Q48 roboRIO log split into 2,341 segments and the CANivore import ran out of memory.
  Neither format restarts its clock inside a file.
- **2026-11-11: Decoder correctness belongs to wpilog-polars and hoot-polars.** Hawk
  Scope tests that it keeps their output intact. bigdata and official-tool exports are
  not oracles. Replaces: requiring official-tool baselines.
- **2026-11-05: Constant offsets only.** `session_time_us = source_time_us + offset_us`.
  Drift is measured as uncertainty, never corrected.
- **2026-11-05: Schema evolution is renames only.** A change in meaning, unit or type is a
  new field, not a mapping. No automatic unit or type conversion, and no general schema
  versioning.

## Query and views

- **2026-11-22: Planning cost accepted; revisit near 1,200 signals per robot.** Planning
  grows about 1.1 ms per published signal even when a query names three (2.85 s at
  2,488). Option then: narrower published views, for example one per subsystem.
- **2026-11-22: Cost target: 2 s and 500 MiB** for a three-signal summary over ten
  matches. The 2 s covers the query, not opening the library.
- **2026-11-22: Analytical views are ordinary views.** No table macros or per-query
  generation; DuckDB's own parser checks queries. Why: a table macro binds to the
  caller's current library and could return another library's values; external readers
  would need `USE`; sqlparser can't parse `ASOF JOIN`.
- **2026-11-22: Cross-source values are a documented query**, not part of `signals`. A
  helper can come later if the query is needed often. Why: carrying inside the old view
  took about 80 s over ten matches.
- **2026-11-22: The whole-session analytical action was removed**, because it was too
  costly at full width.
- **2026-11-22: The 1 MiB SQL input limit stays.** Parser validation of operator-dense SQL
  costs about 224 times its size (128 KiB validated, 256 KiB failed under a 256 MB limit),
  so the worst case is near 4 GiB. Accepted because such queries are rare.
- **2026-11-16: Readable names are plain DuckDB views over a name registry.** Keys never
  change on rename, and retired names are never reused. Rejected: a custom SQL parser or
  rewriting layer (unnecessary), and one wide view across robots (it would coerce types
  silently).

## Storage

- **2026-11-19: DuckLake stays over native DuckDB.** Native scored slightly higher
  overall (4.00 against 3.90) but fails a hard requirement: an ordinary DuckDB client
  must attach to the live library and keep reading while the desktop imports. In the Q72
  test both were slow, so storage was not the cause.
- **2026-11-13: One fixed 15-column table per robot**, with typed value columns and the
  field as data. Why: the old per-field columns made the short Q48 WPILog import take 14.1 s against
  0.83 s, and a three-log import run past 190 s at 2.2 GB against 8.8 s at 232 MiB.
  Rejected: wide per-field columns (1,024 unused columns slowed writes to 18–30 s) and ten
  narrow per-type tables (queries 1.4–4.5 times slower).
- **2026-11-10: The DuckLake catalog is SQLite in WAL mode.** No background service, and
  desktop and CLI processes can both use it. Rejected: an embedded DuckDB catalog (a
  read-only CLI still conflicts with a writer process) and Quack (adds a service; its
  DuckLake support is experimental). With SQLite's default journal, commits blocked
  behind readers; WAL kept the old snapshot through six commits.
- **2026-11-10: One catalog for all robots and seasons.** One catalog committed changes
  to two robots atomically; with separate catalogs the second write was rolled back.
- **2026-11-10: The app enforces source uniqueness itself**, by serializing final
  publication. With PostgreSQL and Quack catalogs, two concurrent clients both saw a
  source as absent and both committed it.
- **2026-11-10: DuckLake for storage, DuckDB for queries.** Snapshot isolation across
  processes, without app-owned publication, reader protection or garbage collection.
  Rejected: Parquet with an app-owned SQLite manifest (custom lifecycle code), native
  DuckDB (one read-write process), Iceberg, Delta and ORC (no interoperability need),
  ClickHouse or chDB (WSL on Windows, experimental Rust bindings, no app-wide snapshot).
- **2026-11-09: WPILog and Hoot share one table per robot.** Filtering by source before
  filling read the same files as separate tables would. Selecting sources before
  filling is what matters: mixing in Hoot timestamps moved a WPILog battery mean from
  11.7456 to 11.6820.

## Import

- **2026-11-11: REV support is deferred indefinitely.** The team works from paired Hoot
  and WPILog recordings. Requirement IDs R16 and local R9 are kept in case it returns.
- **2026-11-10: No handling for files still being recorded.** Logs are copied after
  recording, and both formats survive sudden power loss, so a missing clean shutdown is
  not an import failure.

## Desktop and scope

- **2026-11-14: Native charts and a saved SQL or chart workspace are deferred.** Analysis
  goes through agent-written self-contained HTML reports. Replaces: basic native charts
  in the first release.
- **2026-11-11: Two fixed views, Catalog and SQL.** Replaces an IDE-style shell, which
  repeated navigation across explorer, cards, tabs and drafts and lost session context
  when inspecting fields.
- **2026-11-10: The desktop has no alignment editor.** Corrections go through the CLI or
  an agent, with an HTML preview and an explicit apply.
- **2026-11-10: Single-match viewing belongs in AdvantageScope.** Hawk Scope is for
  analysis across sessions and robots.
- **2026-11-10: Platforms: Windows x64, Linux x64 and Apple Silicon macOS.** Intel macOS
  and Windows ARM are out of scope.
- **2026-11-06: egui/eframe for the desktop.** A GPUI prototype worked but would have
  needed custom viewport navigation and plotting; egui_plot provides them. Rerun was
  rejected from earlier experience: poor results, hard to operate, very long builds.
  This was a judgment of fit, not a benchmark.
- **2026-11-05: Out of scope:** in-app agent chat and model providers (Claude Code and
  Codex run outside the app), and autonomous anomaly detection.

## Process

- **2026-11-22: Test speed.** libduckdb-sys builds at opt-level 2 in dev, and integration
  tests run as two programs: the suite went from about 40 to 15 minutes. Shared template
  fixtures were rejected: about 30–60 s saved, but every absolute DuckLake path would need
  rewriting, and a test could write into the template.
- **2026-11-11: Use the latest dependencies** and record the exact resolved builds,
  rather than spending time choosing versions.

## Open direction

Not built, and still candidates:

- Analyses shared by browser link. Candidate: marimo in the system browser. Shared cloud
  data is now decided; see Sharing and agent access.
