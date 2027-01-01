# Hawk Log Server

Use the same executable on an event laptop and a central host. Either can import and query logs on its own. The laptop can push original files and metadata when connectivity returns. There is no shared database file, replica or local background service.

## Start locally

From an extracted package, run the executable with a persistent data directory.

~~~powershell
./hawk-log-server.exe --data "$HOME/hawk-logs"
~~~

On Linux, run `./hawk-log-server --data "$HOME/hawk-logs"`. For a team host, follow the [deployment guide](deploy/README.md).

To build from source, run these commands from the repository root in PowerShell.

~~~powershell
cargo build --release --locked
./target/release/hawk-log-server.exe --data "$HOME/hawk-logs"
~~~

Open [the local library](http://127.0.0.1:8787). A new local library works without a token or internet connection. Stop the server with Ctrl+C and reuse the same data directory next time. Pass --port to choose another port.

If you already created personal tokens or set HAWK_LOG_TOKEN, the server requests a token by default. To use the browser directly on a trusted laptop while retaining credentials for MCP and Quack, add --local to the server command. The header will say **Local library**. The option cannot be combined with team sign-in.

Local mode trusts the machine. Anyone able to make local requests can potentially read or change this library, including uploading logs to a configured cloud destination. The default listener is on IPv4 loopback. Use `--bind` with a private IPv4 address and all four Suite settings to add a team HTTP listener. Loopback stays available with the same authentication. The local browser API checks the peer, Host, Origin, port and a request header. It rejects forwarded requests. Never proxy a local instance. Use a separate, authenticated server for team access.

## Import and manage logs

Local mode opens **Import logs**. A token-only server opens **Connect to server**. Enter a personal token once and choose **Connect**. Use **Disconnect** to clear the browser session. A team server with suite sign-in opens **Tokens**.

1. In **Import logs**, select a robot or enter a new robot name. **Choose logs** picks individual files. **Choose folder** includes WPILog and Hoot files in all subfolders. The preview shows the team and recording year beside each file. Leave **Team** and **Season** blank to use those values per file. If the selected robot or your entries disagree with a log, choose **Use detected values** to keep the robot name and use the selected values only where information is missing.
2. Leave **Session name** blank for automatic grouping. A name on a row takes precedence over **Default session** for the batch. Remove any unwanted files, then choose **Import logs**. Each completed row shows its assigned session. Choose **View in library** to open it. You can edit and retry failed rows without sending successful files again.
3. Open **Library** to search by session, file or notes. Combine **Robot**, **Event** and **Source** to narrow the list. **No event** finds recordings without an event. Open a session to see all its files, including recordings from other sources. Expand a filename for sample counts, timing offsets and identifiers. **Back to library** keeps your filters. **Clear filters** resets the list.
4. Choose **Edit session** to update the date, event, event code, match number, notes or team knowledge. Clear an override to use recorded values. Edits apply to every recording in that session.
5. To correct a robot assignment, filter **Library**, choose **Select logs**, then **Select all matching logs**. Uncheck any files to leave behind. Expand **Other logs in this session** to include files outside the filter. Changing filters or refreshing clears the selection.
6. Choose **Change robot**, pick the robot or **New robot**, and choose **Review changes**. Expand a session to check filenames before confirming. The move applies to this library in one transaction. If the library changed, refresh and review again.

**Review this import** opens only newly added files from the current import list. **View moved logs** shows the files just reassigned. Neither list survives a page reload.

Moving a whole session keeps its notes, knowledge, edits and timing. Moving part of a session leaves those annotations with the remaining files, uses recorded details for the moved files and recalculates timing for both groups. When a session name is already in use, the incoming group gets a suffix such as **Practice (2)**. No original files need to be reimported.

The browser checks the first 64 KiB of each WPILog and the Hoot header locally. A dated filename can supply a missing year. A Hoot file can inherit the team from WPILogs in the same folder when the year, event and match agree and only one team is identified. The server still checks timing before grouping sessions. Only the filename goes with the upload. Folder paths stay on your device.

Check the season for offseason recordings. Import practice and competition robots separately if they share a team and season. The robot name, team and season together identify a robot in the library.

Start with a new directory. To try one log, import the [two-sample Hoot fixture](tests/fixtures/synthetic-two-double.hoot) and run **Raw samples** under **SQL**. Keep original files for reimport.

## Import scouting data

Open **Import logs** and choose **Import missing matches**. The server checks all identified competition matches in the library against the [FRC Vision Scout match list](https://frcscout.app/data/index.json). It skips matches that already have scouting data and imports each available match once. Keep the tab open. **Stop** finishes the current request. Run the import again to pick up remaining matches or newly published data.

The search uses event codes, recorded match details, filenames and match labels. It recognizes qualifiers and standard double-elimination playoffs. Practice runs and sessions without a recognizable match are skipped. Correct the event code or match number in **Edit session** if needed.

To import or refresh one match, paste a match key such as `2026new_qm33` or a [match download link](https://frcscout.app/data?match=2026new_qm33) and select **Pull match**. For offline import, choose **Upload ZIP** and select a [Vision Scout event ZIP](https://frcscout.app/data) or an archive containing one folder per match with `meta.json` and `frames.json`. No robot assignment is required. An external analyzer can submit the same format.

Choose **SQL** and **Scouting results**. See the [scouting guide](src/mcp/scouting.md) for track, launch and raw JSON queries. A repeat upload of the same pair is unchanged. New exports preserve previous revisions. Backup and restore include scouting exports. Push transfers robot logs only. Pull directly on each server or upload the ZIP there.

### Pull match videos

Under **Import logs**, choose **Pull all videos** to save missing recordings for all identified logged matches and imported scouting matches. Keep the tab open. **Stop** cancels a wait immediately or lets the current request finish. Another run skips saved videos. For a single match, enter its key or FRC Vision Scout link and choose **Pull video**. An agent can request one download with MCP `pull_match_video`.

Bulk downloads pause for 2–5 seconds between matches. If YouTube limits requests, a connection fails or the server is busy, the browser retries after 5, 15 and 45 seconds. It tries any remaining temporary or unexplained download failures once more at the end. Open **Matches without video** for details. Missing, private or incompatible recordings are skipped.

Install [yt-dlp](https://github.com/yt-dlp/yt-dlp/wiki/Installation) and FFmpeg on the server's PATH. See [team host setup](deploy/README.md#match-videos). Only download recordings you have permission to save. The server uses the latest imported scouting metadata or looks it up on FRC Vision Scout if no export is present. It downloads one silent YouTube MP4 at a time, up to 720p, 10 minutes and 256 MiB. Each download needs at least 1.25 GiB free before it starts.

Timing is estimated from the provider's auto-start frame, analysis frame rate and video offset. The server checks for decodable frames near both ends of play. It skips reported unseen intervals and rejects uncertain clocks or cuts. Check the alignment visually before making precise timing comparisons. If the provider has no usable recording, or if the timing needs correction, supply the files manually. Existing files are never replaced.

### Supply video frames manually

Scouting exports contain measurements. To serve images, install FFmpeg on the server's PATH and place a trusted recording at `videos/2026new_qm33.mp4` under the data directory. Add `videos/2026new_qm33.json` beside it. Back up this directory separately. Anyone with library read access can request these images.

Use measured microseconds from auto start and from the beginning of the recording. The following example maps the first 20 seconds of play to a clip with five seconds of pre-roll. Replace these sample values with the recording's timing. List continuous ranges in order, with exclusive stops. Leave out any missing footage or replays. Each range assumes real-time playback.

~~~json
[{"match_start_us":0,"match_stop_us":20000000,"video_start_us":5000000}]
~~~

Request one to six images through MCP `get_match_frames` or POST the following JSON to `/api/frames`. The response includes the actual frame time. A timestamp outside the configured ranges returns a gap. To scan an interval, MCP `get_match_contact_sheet` returns 2 to 16 evenly spaced frames in one labelled image. The MCP `catalog` tool lists the times with video for each match.

~~~json
{"match_key":"2026new_qm33","match_times_us":[6000000,6250000]}
~~~

## Run a query

Open **SQL**, choose an example or enter a read-only query, then select **Run query**. The editor and results stay on this page while you browse the library. **Fields** lists raw names and declared types. **Aligned samples** compares recordings when timing evidence is available.

For signal selection and alignment, use the MCP [build_query tool](src/mcp/recipes.md) or POST to `/api/build-query`. Both generate editable SQL for up to ten fields. A single recording is the default. To compare recordings, explicitly allow multiple sources from one aligned session. The generated SQL keeps each distinct selected timestamp and carries the last known sample forward. Before the first sample the value is null. Use the raw records to check long gaps.

Use `signal_summaries` for whole-recording statistics. Each observed field has a sample count and time range. Numeric summaries exclude NaN and infinity. For a combined mean, weight each mean by its finite count and check the units. Use `records` for individual samples or a time interval.

The server fills in missing summaries when it opens an existing library. New imports and **Reprocess log** update the samples and summaries together. For Hoot files, the importer groups doubles by signal within bounded windows. Reprocess an existing Hoot log to apply this layout. Use `source_sequence` to recover the original order.

## Event names and codes

Both `sources` and `records` expose the event label as `event` and the lowercase season-specific identifier as `event_code`. For example, [FIRST lists Fort Worth as TXFOR](https://frc-events.firstinspires.org/2026/txfor) and [The Blue Alliance uses 2026txfor](https://www.thebluealliance.com/event/2026txfor). Find a session by either value, or use `WHERE event_code = '2026txfor'` in SQL.

The server works offline. It uses the recorded event or a filename hint and keeps an existing year prefix. Otherwise it uses the session date, robot season, filename date or recorded clock, in that order. A missing year or usable event token leaves the code null. Event labels can be short codes or full names. The server does not download a directory of event names. To correct the label or code, edit **Event** or **Event code** in **Edit session**. Overrides apply to all logs in that session and travel with backups and uploads.

## Session names and timing

A recorded event and positive match number take priority. The server also recognizes event and match tokens in filenames such as MAREA_Q5_rio_2026-03-14_16-24-12.hoot and akit_26-03-14_16-24-15_marea_q5.wpilog. The suggested session name for both is **MAREA Q5**. A recording without match evidence uses the filename without its extension.

When **Session name** is blank, the server checks recordings for the same robot, event and match. It recognizes short and year-prefixed event codes and equivalent match labels such as Q5 and QM05. Known years must agree. A unique session must have overlapping recorded wall times or matching enable transitions. Conflicting clock evidence, missing timing or multiple plausible sessions leave the upload separate. Repeated names get a suffix such as **MAREA Q5 (2)**. An identical file keeps its assignment. Existing sessions, backup restores and cloud transfers keep their saved assignments.

To group logs yourself, enter the same session name for each file during upload. This also works for practice runs without event or timing data.

The **Source** column shows the Hoot logger name from the file header, such as **roboRIO Native CAN Bus** or **canivore**. An empty Hoot name displays as **default**. WPILog files display **wpilog**. Find the same value in `sources.source_label` and `records.source_label`. Labels can repeat. Use `source_id` to select one recording. The server reads missing Hoot labels from saved originals on startup.

The server saves the reference file, method, measured clock disagreement in microseconds and any warning with the session offsets. The disagreement is not a guarantee of accuracy. It prefers a WPILog with usable evidence as the reference. Two logs need reliable wall-clock anchors or at least three unambiguous matching enable transitions within 100 ms. Hoot header timestamps have whole-second precision and only help group recordings. A lone recording or a log without a reliable match has no session time. Source timestamps never change. A new reference can change session times, so refresh the library after adding logs.

The [Aligned samples example](src/web/aligned_samples.sql) picks one session with aligned recordings. It takes up to 50 samples from the start of each aligned file and orders them by session time, with a 100-row limit. When no clocks match, it shows up to 100 samples from one log using source_time_us and leaves session_time_us blank. Recordings of different matches have separate clocks.

Timing is read-only. Each server derives it from its own recordings, including on cloud receipt and backup restore. Restore accepts only backups made with the current manifest version, 5. The MCP preview and the /align endpoint provide read-only pairwise diagnostics.

## Team access and MCP

Use a separate personal token for each laptop or script. A shared HAWK_LOG_TOKEN is optional. These commands work while the server is running. Save the secret returned by create immediately. The list command shows the ID needed to revoke it.

~~~powershell
$server = './target/release/hawk-log-server.exe'
& $server --data "$HOME/hawk-team-logs" token create --name 'Event laptop'
& $server --data "$HOME/hawk-team-logs" token list
& $server --data "$HOME/hawk-team-logs" token revoke --id '<id>'
~~~

The server keeps token hashes, OAuth clients and grants in access.sqlite, separate from all queryable tables. Restrict access to the data directory. Treat personal credentials as trusted team access. Team members can read all recordings, upload logs, edit details, save knowledge and push to the configured destination. Revocation applies to new HTTP requests and the next Quack authorization check. It does not cancel running work.

For Hawk suite sign-in, set all four options below. The existing gateway signs members in through Slack. Protect the console, its assets, /tokens and /oauth/authorize. Preserve Host and Origin. Forward the Suite cookie only for browser requests without Authorization. See the [deployment instructions](deploy/README.md) for the WireGuard listener and gateway routes. Use a dedicated HTTPS origin. The signed cookie is verified against the gateway issuer, public key, workspace, audience and member role. After sign-in, **Tokens** lists your active personal tokens. Choose **Create token**, name it and copy the secret before closing the dialog. Choose **Revoke** beside a token and confirm to remove its access. Servers without suite sign-in use the CLI for token management.

~~~powershell
$env:HAWK_LOG_PUBLIC_URL = 'https://logs.example.org'
$env:HAWK_LOG_SUITE_ISSUER = 'https://apps.example.org/'
$env:HAWK_LOG_SUITE_TEAM = 'T01234567'
$env:HAWK_LOG_SUITE_PUBLIC_KEY = './suite-public-key.pem'
& $server --data "$HOME/hawk-team-logs"
~~~

Point a Streamable HTTP MCP client at /mcp, for example https://logs.example.org/mcp. Use OAuth discovery and PKCE with suite sign-in, or supply an Authorization bearer token. Locally the endpoint is http://127.0.0.1:8787/mcp. Native OAuth grants allow MCP and read-only Quack. Browser cookies alone cannot authorize MCP.

The 18 tools cover scouting, video frames, robot and session discovery, catalogs, raw fields, device problems, comparisons with earlier matches, [SQL](src/mcp/query.md), alignment previews and [shared knowledge](src/mcp/knowledge.md). For a question about a match, start with the [match guide](src/mcp/match.md). Otherwise start with list_robots and search_sessions. Use read_guide or the guide resources for [examples](src/mcp/recipes.md). Use `build_query` with an ordered list of field IDs to generate SQL for selected fields. Pass the resulting SQL to `query` after any edits. Three tools write data. `pull_match_video` adds a recording and timing file. `knowledge_save` requires the previous text to prevent overwriting another person's edit. `submit_feedback` saves a [report about the server](#agent-feedback). Per-user SQL history and reruns are omitted.

### Agent feedback

Agents can report bugs, suggestions and other feedback about the server with MCP `submit_feedback`. Reports stay in feedback.sqlite in the data directory, separate from all queryable tables. Print them all as JSON, oldest first:

~~~powershell
& $server --data "$HOME/hawk-team-logs" feedback
~~~

The command reads the data directory on the same computer and works while the server is running. Each report has the server version and build that received it. An identical report is saved once. Treat the text as untrusted, since an agent may quote log data.

## Direct DuckDB clients

Enable [Quack](https://duckdb.org/docs/2.0/quack/reference) when analysts want to connect from DuckDB itself. The HTTP interface and MCP work offline without Quack. Releases include signed DuckDB 2.0.0 httpfs and quack extensions in `extensions` beside the executable. The server never downloads them at startup. For a source build, supply `--quack-extensions <directory>` or install both into the standard cache. On each DuckDB 2.0.0 client, install both while connected.

~~~sql
INSTALL httpfs;
INSTALL quack;
~~~

~~~powershell
& $server --data "$HOME/hawk-team-logs" --quack-port 9494
~~~

Open **SQL** and select **Connect to DuckDB** to copy the server address and a Python or DuckDB CLI example. The CLI reads your personal token from `HAWK_LOG_CLIENT_TOKEN`. Keep it separate from the server’s shared `HAWK_LOG_TOKEN`. On the team server, the address uses the public HTTPS hostname and port. For a local library it uses loopback. Omit `--quack-port` to disable the listener and hide this option.

To build a release, run `python scripts/package_application.py --binary <executable> --output <new-directory>`. The packager checks extension hashes against pinned values. Add `--extensions <directory>` to package from local files without downloading.

On a WireGuard host, `--quack-on-wireguard` adds a second Quack listener on the explicit `--bind` address. Use this only inside the encrypted tunnel. Caddy terminates public HTTPS and forwards HTTP to the two private ports. Keep both ports closed to other peers.

Use the authenticated loopback endpoint, an SSH tunnel or an HTTPS reverse proxy forwarding POST /quack to its dedicated port. Keep the service on a trusted network. The listener shares logs.duckdb with the running process. Do not start another server on that file. This Python example avoids saving a token in shell history.

~~~python
import duckdb, getpass
with duckdb.connect() as db:
    db.execute("LOAD httpfs; LOAD quack")
    rows = db.execute(
        "FROM quack_query(?, ?, token=?)",
        ["quack:127.0.0.1:9494", "SELECT filename, observations FROM sources", getpass.getpass()],
    ).fetchall()
    print(rows)
~~~

DuckDB ATTACH also works. With a scoped client secret already configured, run `ATTACH 'quack:127.0.0.1:9494' AS hawk` and read hawk.records. Quack checks a team token on connect and verifies the session again on prepare through [DuckDB's authorization hooks](https://duckdb.org/docs/2.0/quack/security). Only approved analytical SQL, catalog discovery and transaction boundaries are allowed. Use the app to modify data. By default, up to 16 native connections share the database. The browser and MCP row, byte and time limits do not apply to direct Quack result streams. Limit query scope and enforce process memory limits on the host.

## Send event logs to a team server

Start a second instance on the team host using its own data directory and a personal token for the laptop. For remote access, proxy that instance over HTTPS at a dedicated origin. Allow request bodies up to 133 MiB and long-running uploads. This is a trusted-team server. Anyone with its token can query all data, upload files and edit metadata. Use private network access and keep the token separate from the laptop login.

On the event laptop, set these variables before starting the server. The URL is the origin of the central **hawk-log-server**. The credential is read by the laptop process, never returned to the browser or saved in DuckDB.

~~~powershell
$env:HAWK_LOG_CLOUD_URL = 'https://logs.example.org'
$env:HAWK_LOG_CLOUD_TOKEN = Read-Host 'Team server token' -MaskInput
./target/release/hawk-log-server.exe --data "$HOME/hawk-logs"
~~~

Use PowerShell 7 for -MaskInput. For a local trial, run the second instance with a different data directory and --port 8788 and use http://127.0.0.1:8788 as the destination.

In **Library**, open **Cloud uploads**, check the destination, and select **Upload to cloud**. This explicitly pushes the entire local catalog. Leave the destination unset for local-only operation. Nothing is sent automatically.

- The laptop submits batches of up to 64 SHA-256 hashes and their metadata. The server requests only missing files. It checks the digest and decodes the originals into its own database. File names are not identities.
- A retry checks the destination again. An interrupted transfer resumes at file granularity. Receipts are tracked per destination and content hash. A changed metadata fingerprint returns the entry to pending.
- The cloud owns previously published edits. Differences in robot, session, type or shared notes produce **Needs review**. A push never overwrites them. For logs already published, use **Change robot** separately in each library and check session names and details before retrying. No downloads, deletions or full two-way sync occur.
- Each upload commits independently. One writer handles imports, catalog edits and transfers. Four independent readers serve browser and MCP queries against committed snapshots. Further queries wait up to five seconds for a reader. A busy writer or exhausted reader pool returns HTTP 503 on the log API.

## Storage and SQL

The data directory contains `logs.duckdb` and originals named by their SHA-256 digest and extension. Keep both. SQL is the read interface. Use the browser or authenticated endpoints for writes.

| Relation | Contents |
|---|---|
| robots | Stable ID from exact trimmed name, optional team and season |
| sessions | Stable ID from robot ID and session label, date, event name, code and match overrides, notes |
| source_files | Original content hash, first filename, format, recorded event and match, sample count and time bounds |
| hoot_headers | Logger name and approximate start time from the original Hoot header |
| alignments | Source assignment, reference source, signed offset, method, residual and warning |
| import_diagnostics | Decoder revision, decode time, declaration count and Hoot frame diagnostics |
| sources | File, robot and session information with overrides applied |
| source_events | Derived label, event code and clock year per recording |
| fields | Raw names, declared types and metadata for each signal declaration |
| knowledge | Team context for each session |
| records | Typed samples, raw name, event, event code, source and session timestamps |
| periods | Half-open game intervals in source microseconds from enabled and autonomous flags |
| uploads | Local transfer results and timestamps by destination |

The server streams typed Arrow batches from both decoders into DuckDB. It keeps each update, including repeated writes at the same timestamp. Batches group values by type, so use `ORDER BY source_sequence` to recover file order for one source. A WPILog entry ID can be reused after a Finish record. Each new declaration gets a distinct field ID.

For Hoot text signals the server stores each distinct field and text pair once per recording and uses an integer key for each update. Once a batch brings the dictionary to 32,768 entries, later text batches use regular storage to bound memory. Both paths expose the original text in `records.value_varchar`. Existing recordings stay readable without rewriting the database.

Session labels are scoped to a robot. Raw microseconds can repeat. Use source_id and source_sequence to identify samples. Check the timing status before comparing files. A blank offset makes session_time_us null. Session grouping alone does not establish alignment. Use source_time_us for one file and session_time_us only across aligned recordings of the same session. For deterministic ASOF joins, reduce equal times first with arg_max(value_double, source_sequence).

~~~sql
SELECT s.event, s.match_number, s.filename, min(r.value_double) AS lowest_volts
FROM records r
JOIN sources s USING (source_id)
JOIN periods p ON p.source_id = r.source_id
  AND r.source_time_us >= p.start_us AND r.source_time_us < p.stop_us
WHERE r.name = '/SystemStats/BatteryVoltage' AND p.mode = 'teleop'
GROUP BY s.source_id, s.event, s.match_number, s.filename
ORDER BY lowest_volts
~~~

## Phoenix signals in Hoot logs

For firmware major version 26, Hawk reads TalonFX on classic CAN and CAN FD, CANcoder and Pigeon 2 on CAN FD, and CANdle on classic CAN. The log must contain the device version and supported status frames. See the [decoder's signal list](https://github.com/willtoth/hoot-polars/blob/69a28a7584ef387a534c2b91c7e161e70bc727e5/docs/compatibility.md) for coverage.

In **SQL**, search for names like `cancoder_7_absolute_position` or `pigeon2_7_yaw`. The number is the CAN ID. A CANcoder and a Pigeon 2 can share an ID without mixing their readings.

## Reprocess a recording

In **Library**, open a session and expand a filename. Check the decoder revision, warnings and clock evidence. Choose **Reprocess log** to decode that recording from the saved original on this server. A duplicate upload keeps the existing import. Reprocessing verifies the original first, replaces decoded fields and samples, and recalculates session timing in one transaction. A failed attempt keeps the previous data. Session assignments, notes and knowledge stay in place. Refresh any saved field selections after reprocessing.

The library flags a changed decoder revision. Recordings imported before diagnostics were added have an unknown revision until reprocessed. Hoot details include unsupported frames, out-of-order frames and recovery of an incomplete ending. Inspect import_diagnostics.report_json for the full Hoot report. Reprocessing is local to each server. For a full rebuild, [restore to a new directory](#back-up-and-rebuild).

## Agent evaluations

The [MCP evaluations](evals/README.md) check six known answers using a disposable synthetic library. The optional live run measures agent answers and tool calls.

## Back up and rebuild

Stop the instance first. Use destinations that do not exist. Backups are private and include the raw files and a versioned manifest with their metadata and agent feedback. They exclude access.sqlite, upload receipts and decoded telemetry. Set up credentials separately after restoring. Restore verifies file hashes, recreates the data and publishes the new directory only on success.

~~~powershell
$server = './target/release/hawk-log-server.exe'
& $server --data "$HOME/hawk-logs" --backup-to "$HOME/hawk-event-backup"
& $server --data "$HOME/hawk-rebuilt-logs" --restore-from "$HOME/hawk-event-backup"
~~~

## HTTP endpoints

Browser API endpoints under `/api/` accept POST with a personal or shared bearer token, a verified same-origin team session, or direct local browser access when enabled. Explicit Authorization takes precedence over cookies. The separate `/align`, `/manifest` and `/receive` endpoints require bearer credentials. Health is public at `/health`. Unknown paths return HTTP 404.

| Path | Request and response |
|---|---|
| /api/logs | Raw file body or a single gzip stream with `Content-Encoding: gzip`. Both the request body and the original must fit the 128 MiB limit. Hashes and stored files use the original bytes. URL-encode robot and filename. Optional parameters are team, season and session. Returns sha256, source_id, session, observations and duplicate. |
| /api/logs | For scouting, use `application/json` with `{"provider":"frcscout","match_key":"2026new_qm33"}` or `application/zip` with raw ZIP bytes. Limit 128 MiB compressed, 16 MiB per JSON file, 1 GiB total JSON and 2,048 archive entries. Inspect the returned array for imported, unchanged and failed matches. |
| /api/frames | JSON with match_key and match_times_us, or source_id and log_times_us for a log that is linked to a match. Returns an array with JPEGs as jpeg_base64 or a per-time error. |
| /api/videos/missing | Empty body. Returns the list of match keys to check in `available`, the count already saved in `covered`, and `unidentified_sessions`. |
| /api/videos/pull | JSON with `match_key`. Returns `imported` or `unchanged`. A 404 means the metadata or recording is unavailable. Temporary errors include throttling (429), upstream connection failure (502), busy (503) and download timeout (504). Other unclassified downloader failures return 424. |
| /api/scouting/missing | Empty body. Returns available and unavailable match keys without scouting data, the count already covered and the number of unidentified sessions. Send each available key to /api/logs with provider `frcscout` and `only_missing: true` to preserve concurrent imports. |
| /api/catalog | Empty body. Returns the catalog revision, scouting matches, entries, read-only recordings keyed by SHA-256, cloud destination or null, and upload statuses. |
| /api/reprocess | JSON with sha256. Re-decodes one retained original and returns an import receipt. Requires personal token, shared API token or same-origin browser access. |
| /api/metadata | JSON with entry containing edited details and expected containing the previous metadata object. Stale edits return 409. |
| /api/move-logs | JSON with revision, hashes, robot, team, season and apply. Preview with apply set to false, then confirm with the same revision and apply set to true. A stale revision returns 409. |
| /align | JSON with sha256 and reference_sha256 for a preview. For manual matching or correlation include a [proposal](src/core/store/alignment.rs). This never writes offsets. |
| /api/build-query | JSON with field_ids (1 to 10 distinct declarations), optional timestamps (any or first, default any), carry (default true) and allow_multiple_sources (default false). Set allow_multiple_sources to true for a deliberate comparison of aligned logs in one session. Returns sql, clock, value column names and snapshot_id. |
| /api/query | Single analytical SELECT or WITH as UTF-8 text. Returns columns, rows, complete and truncation details. BIGINTs are decimal strings and blobs are base64. |
| /api/push | Empty body. Sends to the configured destination and returns per-file statuses. Inspect statuses even on HTTP 200. |
| /manifest | Array of entries. Returns decisions in order. |
| /receive | Four-byte big-endian JSON length, UTF-8 entry JSON and original bytes. Returns an import receipt. |

HTTP limits include 128 MiB per file, four million samples and 65,536 declarations per WPILog, 16 MiB per WPILog record, 4 MiB per manifest, 16 KiB per SQL statement, 20 seconds for query execution, 1,000 rows and 4 MiB of JSON per query.

The builder emits ordinary SQL and creates no views or macros. Browser and MCP reads use the analytical SQL validator. The Quack authorization hook also uses that validator, with additional client catalog functions and transaction controls.

## Resources and concurrent reads

The catalog, browser queries and MCP reads use separate connections to see committed data during imports. Writes are serialized. Quack has its own connection limit. All connections share DuckDB's workers, buffer budget and spill space. Use an OS memory limit for the complete process.

| Option | Environment variable | Default |
| --- | --- | --- |
| `--threads` | `HAWK_LOG_THREADS` | 4 |
| `--memory-mib` | `HAWK_LOG_MEMORY_MIB` | 512 |
| `--spill-mib` | `HAWK_LOG_SPILL_MIB` | 512 |
| `--query-slots` | `HAWK_LOG_QUERY_SLOTS` | 4 |
| `--quack-port` | `HAWK_LOG_QUACK_PORT` | Disabled |
| `--quack-connections` | `HAWK_LOG_QUACK_CONNECTIONS` | 16 |
| `--quack-extensions` | `HAWK_LOG_QUACK_EXTENSIONS` | Bundled files, then the DuckDB cache |

To exercise concurrent readers from a source checkout, install `duckdb==2.0.0` for Python. Run each command separately under an OS memory cap. Both use disposable libraries. The benchmark compares raw reads and summaries and checks that clients can see committed recordings during uploads.

~~~sh
python scripts/check_quack.py <packaged-executable>
python scripts/benchmark_season.py <packaged-executable> --matches 1 --clients 1
~~~

Measure peak memory before increasing the client count to four, then increase the match count to test overlap. Use `--folder <log-directory>` in place of `--matches` for a copy of real recordings.
