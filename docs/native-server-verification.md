# Native log server verification

## Hoot text dictionary

December 19, 2026, Windows x64. Each release build imported a copy of the same P4 CANivore file into a fresh database. The first pass followed the table order, the second reversed it. Each cell shows the first and second results. The import timer covers the HTTP request through commit and response, with the source already in memory. Database size excludes the retained original. Queries ran after reopening the database read-only, first scanning all rows for parity, then checking one double field's count and bounds, then counting text updates and distinct values. These are individual runs, with no guarantee of a warm file cache.

| Build | Import (s) | Database (MiB) | One double field (s) | Text query (s) |
|---|---:|---:|---:|---:|
| Previous Arrow writer | 49.84 / 36.35 | 648.3 / 648.5 | 0.496 / 0.389 | 0.361 / 0.300 |
| Text dictionary | 24.73 / 22.94 | 626.0 / 626.0 | 0.383 / 0.398 | 0.282 / 0.253 |
| Dictionary with device groups | 22.81 / 23.12 | 491.8 / 491.8 | 0.943 / 0.991 | 0.405 / 0.449 |

All versions returned 102,436,975 updates. Counts, sum and XOR of hashes over both IDs, sequence, timestamp and the four observed value types matched. Field and source metadata, single-field bounds and text statistics matched too. The dictionary represented 18,589,872 text updates using 311 distinct field and text pairs. The grouped experiment packed adjacent updates from each device at the same time into parallel lists within typed batches and expanded them in the view. It retained every sequence. It used less space but slowed single-field reads, so the release uses just the dictionary. The same checks also passed on a 6,995,466-update file.

The P4 workflow with two WPILog uploads first took 32.16 s for the Hoot request, 903 MiB peak for the workflow. This separate run included concurrent compilation of the experimental build. Another check preserved Q5's +33,942,416 µs offset on both Hoot sources. A mixed database preserved text from earlier uploads, detected a duplicate and reopened with the new dictionary. A synthetic 32,770-message check exercised the fallback after a full batch of unique strings. No updates were lost.

The release executable has SHA-256 `23134359d1e7c865af9547fc74d63245a0377d93180a5d20153b3a41b1e5ab94`. The initial native suite passed 27 tests. The new text fixture test first expected encoded timestamps. After correcting only that test for Hoot's one-microsecond normalization, its focused rerun passed. All 28 tests have passing results. The source inventories, exact commands and output logs are recorded locally in `target/wpilib-comparison/dict-verification.md`. The two large comparison passes used 3 GiB Windows Job Objects, the smaller checks used 1,536 MiB. Each run used a temporary library and cleaned up its spill directory.

## Native Arrow imports

December 18, 2026, Windows x64. The server uses hoot-polars `5d0a856` and wpilog-polars `073dbec` with their Arrow features. The release executable has SHA-256 `51b42d43778fef060c0db3824c52ce44dce7a6f973ebc4cdaa919150d91adc58`. This build reused the compiled DuckDB 1.20000.1 library with matching bundled bindings, JSON and Parquet.

The table compares one run per build, using the same three uploads in order and an empty temporary library for each run. Each time covers local HTTP upload through the committed response, including schema discovery. Files were read before starting the timer. The previous build is the compact writer measured below.

| Input | Updates | Previous build | Arrow |
|---|---:|---:|---:|
| First WPILog | 3,291,786 | 5.87 s | 4.69 s |
| Second WPILog | 268,374 | 0.61 s | 0.57 s |
| CANivore Hoot | 102,436,975 | 54.17 s | 36.98 s |

Both runs reopened the database and recognized the duplicate Hoot upload. Peak process memory for the three-file workflow was 947.26 MiB previously and 950.08 MiB with Arrow, under a 1,536 MiB Windows Job Object. The new server also recovered the expected +33,942,416 µs offset in a separate paired Q5 import.

Separate before-and-after checks compared field and source metadata, time bounds and the sum and XOR of row hashes including source, field, sequence, timestamp and typed values. All matched for 163,667 WPILog updates and 6,995,466 Hoot updates. The native server suite passed all 27 tests, including every scalar and list payload type, empty lists, ID reuse, and rollback on an invalid update after a complete block.

## CANivore import performance

December 18, 2026, Windows x64. Source inventory `compact-state.txt` and the independent recheck `compact-confirm.txt` both have SHA-256 `eb3ff7fed271893cfcf7be64c6604fe86dd8d0abd29d664e45a0ea757ad1de56`. The release executable has SHA-256 `6021549ba3c53320c801948497038998fe0153ed832019aeb3ec21c32c90f99f`. The profiling executable `db6a593bcb9fa9544ad558090028782e29f6862b72b9a92fabbee16395243ae5` used the previous writer with timers. Two preliminary builds reused that library and were excluded. The final release dependency manifest includes the new doubles writer and no profiling sources.

Each server used a temporary library and a 1,536 MiB Windows Job Object. The timings below measure one local HTTP import through the response, with the file already read. Database shutdown is separate. On the smaller P4 recording the old writer spent 6.53 s of 9.01 s in DuckDB append and flush calls. Preparing Arrow batches took 0.66 s, schema discovery 0.08 s and session selection and alignment together under 0.03 s. The fast path stores one numeric key per double sample, with source and field IDs once per channel. Use `records` to query all signal types.

| Recording | Samples | Import time | Peak MiB |
|---|---:|---:|---:|
| P4 14-38-31, original writer, parity run | 6,995,466 | 9.16 s | 203.76 |
| P4 14-38-31, compact writer, parity run | 6,995,466 | 3.63 s | 196.73 |
| Q5 CANivore | 34,470,490 | 17.75 s | 397.15 |
| P4 14-20-12 CANivore | 102,436,975 | 51.90 s | 717.18 |
| P4 14-20-12 CANivore after both P4 WPILogs | 102,436,975 | 54.17 s | 947.26 |
| Q5 CANivore after its WPILog | 34,470,490 | 18.70 s | 535.54 |

The small P4 comparison included 5,721,592 doubles, 1,269,550 strings, 4,308 booleans and 16 integers. Both writers gave the same counts, sum and XOR of row hashes over the two public IDs, sequence, time and four payload columns. A single signal's time and value bounds matched. Reopening the previous database with the new executable preserved these results and detected a duplicate. DuckDB used two threads, a 256 MiB memory setting and a 256 MiB spill limit for these checks.

~~~powershell
cargo fmt --all -- --check
git diff --check
cargo build --release --locked --features native-server --bin hawk-log-server -j 1
cargo test --locked --features native-server --lib --bin hawk-log-server --no-run -j 1
Set-Location target/wpilib-comparison
python run.py phase-base python phase.py ../release/profile-server.exe small
python run.py phase-compact-final python phase.py ../release/hawk-log-server.exe small
python run.py compact-parity-old python parity.py ../release/profile-server.exe ../release/hawk-log-server.exe
python run.py compact-parity-new python parity.py ../release/hawk-log-server.exe
python run.py compact-q5 python phase.py ../release/hawk-log-server.exe q5
python run.py compact-p4 python phase.py ../release/hawk-log-server.exe p4
python run.py compact-p4-session python p4pair.py ../release/hawk-log-server.exe
python run_root.py compact-server ../debug/deps/hawk_log_server-353e7bc9cea843e5.exe --test-threads=1
python run_root.py compact-lib ../debug/deps/hawk_scope-7f8a8b6752f1c730.exe --test-threads=1 core::import::native:: core::alignment::tests::
python run.py compact-quack python ../../scripts/check_native_quack.py ../release/hawk-log-server.exe --extensions ../release/quack
python run.py compact-q5-pair python phase.py ../release/hawk-log-server.exe q5 pair
~~~

All 25 native server tests, 13 selected library tests and six Quack checks passed. The checks used copies of the files and left the team library closed. The P4 run produced three distinct sessions without verified offsets. Reopening that database and submitting the Hoot again returned a duplicate. The Q5 pair shared a session with the expected Hoot offset of +33,942,416 µs. The full folder and repository-wide suite were not run.

## Recursive import preview

December 18, 2026, Windows x64. Source inventory `target/wpilib-comparison/folder-state.txt` and its post-build check both had SHA-256 `101c367c8079dd228b0a41fdd6de488e6a363b4f4fb85b12c9630caef497e81c` using the inventory scope below. The additional Node test file had SHA-256 `3eeb74a6c61fdcd9f42bcd1a89c0918f118304c32feb3c1d51b2c4ec247bb6e0`. The release executable had SHA-256 `bf5ba2543caa7fd3adf683eaf393f6dd51edd54beb7a73122f3f8710988f3f8e`.

~~~powershell
node --check src/native_server/preview.mjs
node --check src/native_server/logs.js
cargo fmt --all -- --check
git diff --check
cargo build --release --locked --features native-server --bin hawk-log-server -j 1
cargo test --locked --features native-server --bin hawk-log-server --no-run -j 1
Set-Location target/wpilib-comparison
$env:PYTHONIOENCODING='utf-8'
python run.py folders-unit node --test ../../tests/import_preview.test.mjs
python run.py folders-release python folder_ui.py ../release/hawk-log-server.exe
python run.py folders-console python console_ui.py ../release/hawk-log-server.exe local
python run_root.py folders-server ../debug/deps/hawk_log_server-353e7bc9cea843e5.exe --test-threads=1
python run.py folders-cloud python console_ui.py ../release/hawk-log-server.exe cloud
~~~

All runs passed under individual 1,536 MiB Windows Job Objects. The local wrappers recorded exit codes and peak commit in results.jsonl and saved stdout and stderr by run label. The full repository suite was not run.

| Run | Result | Peak MiB |
|---|---|---:|
| folders-unit | 4 passed, 0 failed | 22.64 |
| folders-release | 3 browser checks passed | 216.75 |
| folders-console | 2 browser checks passed | 257.48 |
| folders-server | 23 passed, 0 failed | 52.47 |
| folders-cloud | 2 browser checks passed | 180.59 |

Edge previewed 72 real files without posting a log. It detected team 2713 for 24 WPILogs and matched 48 Hoot files. It showed 71 recordings from 2026 and one from 2024 at both 390 and 1200 pixels. A separate temporary library received three synthetic logs in two seasons. The browser checks covered conflict cancellation, using detected values, stored metadata, removing a matching WPILog, retrying a failed upload, duplicate handling, library navigation, SQL examples, bearer access and a loopback cloud push.

## Log management console

December 17, 2026, Windows x64. The working tree was based on e503db23f1a274eb8053fcf7d6d0af324db5ca6a. The SHA-256 of target/wpilib-comparison/console-code.txt was e61994ad33e809e7a209d8784129caa07514e4faf27fe55b237c668fa23a906b. It covers Cargo.toml, Cargo.lock, src, Rust tests and scripts/check_native_quack.py.

~~~powershell
cargo fmt --all -- --check
git diff --check
cargo test --locked --features native-server --lib --bin hawk-log-server --no-run -j 1
cargo build --locked --features native-server --bin hawk-log-server -j 1
~~~

Local checks ran individually from target/wpilib-comparison using a 1,536 MiB Windows Job Object. Server checks used temporary libraries. The wrappers record stdout, stderr and peak process commit for each run.

~~~powershell
python run_root.py console-server ../debug/deps/hawk_log_server-353e7bc9cea843e5.exe --test-threads=1
python run_root.py console-lib ../debug/deps/hawk_scope-7f8a8b6752f1c730.exe --test-threads=1 server:: core::access::
python run.py console-team python console_ui.py ../debug/hawk-log-server.exe team
~~~

- All 23 native server tests and six selected shared library tests passed. The new Rust test uses the suite signing fixture and real token handlers to check form validation, one-time disclosure, HTML escaping, ownership and revocation. The repository-wide test suite was not run.
- The team browser check passed in Edge with sample form responses and the actual token template, scripts and stylesheet. It checked creation, copying, dismissal, cancellation and confirmed revocation. No external sign-in provider was involved.

The release build finished December 18 using the same source inventory. The SHA-256 of target/release/hawk-log-server.exe was 4caa81b63016594ad81aaf9cbf209cf4f2262a4c212b7c4c8a9a26bf42fdbbc8. The following release checks used the same memory cap and isolated test libraries.

~~~powershell
cargo build --release --locked --features native-server --bin hawk-log-server -j 1
Set-Location target/wpilib-comparison
python run.py console-release-local python console_ui.py ../release/hawk-log-server.exe local
python run.py console-release-cloud python console_ui.py ../release/hawk-log-server.exe cloud
python run.py console-release-team python console_ui.py ../release/hawk-log-server.exe team
python run.py console-release-quack python ../../scripts/check_native_quack.py ../release/hawk-log-server.exe --extensions ../release/quack
~~~

- All three Edge runs passed at 1200 and 390 pixel layout widths. The local run checked mixed imports, retrying only failed files, duplicate detection, session edits, robot selection, event and source filters, back navigation, refresh, SQL examples and errors. The cloud run checked a push between temporary servers, connection with a personal access token, rejection of an incorrect token and disconnect. The team run exercised the token UI with sample form responses as above.
- All six Quack checks passed, including generated SQL, concurrent readers and live credential revocation. Peak process commit was 278.71 MiB for the local run, 177.05 MiB for cloud, 200.77 MiB for team and 51.91 MiB for Quack.

## Source labels and automatic pairing

December 17, 2026, Windows x64. The working tree was based on e503db23f1a274eb8053fcf7d6d0af324db5ca6a. The source inventory in target/wpilib-comparison/recording-labels-verified.txt covers Cargo.toml, Cargo.lock, src, Rust tests and scripts/check_native_quack.py. Its SHA-256 is b59bfd9a8029356fb45317b86a87de2377cfa80da9a97faf672139d847bfa9fc. The debug server SHA-256 is c593eb11ce203349d28e8051d99739e27226d321e1240f1834e843541bd1e5fe. The existing release server stayed running.

~~~powershell
cargo fmt --all -- --check
git diff --check
cargo build --locked --features native-server --bin hawk-log-server -j 1
cargo test --locked --features native-server --lib --bin hawk-log-server --no-run -j 1
~~~

Tests ran individually in target/wpilib-comparison under a 1,536 MiB Windows Job Object. The local harness records each command, output and peak process commit. Each server check uses a temporary library with a 512 MiB spill cap.

~~~powershell
python run_root.py labels-library ../debug/deps/hawk_scope-7f8a8b6752f1c730.exe --test-threads=1 core::import::native:: core::alignment::tests::
python run_root.py labels-server ../debug/deps/hawk_log_server-353e7bc9cea843e5.exe --test-threads=1
~~~

- All 13 selected library tests and all 22 native server tests passed. They cover both upload orders, matching aliases, incompatible years, replays, ambiguous matches, explicit sessions, missing timing, reopening, MCP discovery and rebuilding from originals. The repository-wide suite was not run.
- The initial MAREA Q5 check exposed a 2.39 second difference between header-based and transition-based offsets. Using the Hoot header for overlap and enable transitions for precise alignment fixed it. A regression test checks that genuinely disjoint recordings remain separate.
- Before the final table layout edit, inventory recording-labels-final.txt had SHA-256 eeb9de5411903373ceaa27832659251ffeb1c011fc3125e6cd96ce326c53d32a. The command `python run.py labels-pair-final python recording_labels.py ../debug/hawk-log-server.exe 2 reverse` passed with the roboRIO Hoot first and the WPILog second. The offset was +33,942,416 us and peak process commit was 267.17 MiB. The earlier single WPILog check peaked at 243.12 MiB. The previous CANivore measurement of 462 MiB plus the pair peak gave an estimate of 729 MiB for the three-file check.

The debug three-file run (`python run.py labels-real-trio python recording_labels.py ../debug/hawk-log-server.exe 3`) hit the 120-second decode deadline on the 34,470,490-sample CANivore file. The server returned HTTP 408. Peak process commit was 460.90 MiB. The optimized build used the same deadline and memory cap. Its local preview manifest points at the same library and main.rs, copies Cargo.lock and names the executable hawk-log-server-preview.exe so the running server is unaffected. Its SHA-256 is f09eb029876b7cca91fec4b157cbe71168a0859e20b22bef631c796ee5007d3c.

~~~powershell
cargo build --manifest-path target/wpilib-comparison/preview/Cargo.toml --target-dir target --release --locked --features native-server --bin hawk-log-server-preview -j 1
Set-Location target/wpilib-comparison
python run.py labels-preview-pair python recording_labels.py ../release/hawk-log-server-preview.exe 2 reverse
python run.py labels-preview-trio python recording_labels.py ../release/hawk-log-server-preview.exe 3
python run.py labels-preview-quack python ../../scripts/check_native_quack.py ../release/hawk-log-server-preview.exe --extensions ../release/quack
python run.py labels-preview-editor python source_pair.py ../release/hawk-log-server-preview.exe
~~~

Both optimized imports passed, first with Hoot first and then WPILog first. Peak process commit was 266.35 MiB for the pair and 646.10 MiB for the trio. The three-file check finished in 59.31 seconds. The three sources appeared together as MAREA Q5 with event code 2026marea. The wpilog offset was zero and both roboRIO Native CAN Bus and canivore had +33,942,416 us. Edge verified labels, search and field selection at desktop and mobile widths. All six Quack checks and three editor and MCP checks passed.

## Recording selection and event codes

December 17, 2026, Windows x64. The working tree was based on e503db23f1a274eb8053fcf7d6d0af324db5ca6a. The inventory of Cargo.toml, Cargo.lock, src, Rust tests and scripts/check_native_quack.py in target/wpilib-comparison/source-event-final.txt has SHA-256 7e68323cf2983b1d84b4c2f20ed29f37949043663bfd29d0a779c054836d9908. The release server was running, so tests used the debug executable with SHA-256 b23a8f0b22a85c9eeb1546c946c045cc5ce3533b362660e3a78efe66fe4f3860.

~~~powershell
cargo build --locked --features native-server --bin hawk-log-server -j 1
cargo test --locked --features native-server --bin hawk-log-server --no-run -j 1
cargo fmt --all -- --check
git diff --check
~~~

The following ran individually under a 1,536 MiB Windows Job Object in target/wpilib-comparison. The first two checks preceded a layout-only edit to index.html. Their inventory source-event-state.txt has SHA-256 59943a2675cb95e1182937c0bcb3023a0cc785b0c860366ae9ee87a01cfa4c7c.

~~~powershell
python run_root.py event-focused ../debug/deps/hawk_log_server-353e7bc9cea843e5.exe --test-threads=1 event_keys discovery_and_queries builder_scopes aligned_example shared_metadata
python run.py event-reopen python event_reopen.py ../debug/hawk-log-server.exe
python run.py source-single-final python source_events.py ../debug/hawk-log-server.exe
python run.py source-pair-final python source_pair.py ../debug/hawk-log-server.exe
python run_root.py source-event-tests ../debug/deps/hawk_log_server-353e7bc9cea843e5.exe --test-threads=1
python run.py event-fortworth python event_txfor.py ../debug/hawk-log-server.exe
python run.py source-event-quack python ../../scripts/check_native_quack.py ../debug/hawk-log-server.exe --extensions ../release/quack
~~~

- Six focused tests and all 22 native server tests passed, including event detection and overrides, cloud transfer, restore, source selection and alignment. The repository-wide suite was not run.
- An existing three-log database copy returned 2026txcmp2 for all recordings across two opens. The two Edge harnesses passed six checks covering automatic carry, same-log filtering, explicit comparisons, MCP, editing and searching.
- A copied TXFOR E1 log imported as sample.wpilog with no season returned TXFOR and 2026txfor. The five selected fields produced 32,107 timestamps, a 100-row preview and six columns including the clock. Peak process commit was 483.35 MiB.
- All six Quack checks passed, including generated SQL, concurrent readers and token revocation.

## Automatic timestamps in the editor

December 17, 2026 on Windows x64, based on e503db23f1a274eb8053fcf7d6d0af324db5ca6a. The SHA-256 of target/wpilib-comparison/automatic-clock-state.txt is fa7e076cabbc8aec40b81a4e3c222bd85545c70498c2691146914702fd8dd4e5. Only src/native_server/index.html changed in the source inventory since the default timestamps checks below. The release SHA-256 is edf949472609148a9162eb79432882a7502b586714133407f87ba2b66e2d04c6.

~~~powershell
cargo build --release --locked --features native-server --bin hawk-log-server -j 1
git diff --check
~~~

The local Edge and MCP harnesses ran separately in target/wpilib-comparison under a 1,536 MiB Windows Job Object with temporary libraries.

~~~powershell
python run.py automatic-one python automatic.py
python run.py automatic-pair python automatic_pair.py
~~~

All six checks passed. The first run peaked at 230.44 MiB. Selecting a schema definition first kept all five timestamps. Reversing two signals preserved the timeline. Both SQL filters in the editor guide agreed with explicit first-field sampling through MCP. The second run peaked at 239.18 MiB and covered a single log, aligned logs, and editor interactions including mixed-session rejection and a 390 px viewport. The unchanged Rust query code retains the 20-test result below.

## Default timestamps and elapsed time

December 17, 2026 on Windows x64, based on e503db23f1a274eb8053fcf7d6d0af324db5ca6a. Inventory target/wpilib-comparison/timing-final-state.txt covers Cargo.toml, Cargo.lock, src, Rust tests and scripts/check_native_quack.py. SHA-256 was 326f593ae103883f9df605040c333fb6023d06a9c7a6b9accd0e6ae66194a2bb. The running release was left intact. The tested debug executable has SHA-256 28d0309cd9cb1a81d784ca7acfa666a094bfe0643da3d639293926756e49732d.

~~~powershell
cargo test --locked --features native-server --bin hawk-log-server --no-run -j 1
cargo build --locked --features native-server --bin hawk-log-server -j 1
cargo fmt --all -- --check
git diff --check
~~~

Local harness commands ran separately under the 1,536 MiB Windows Job Object from target/wpilib-comparison. The baseline used the release from the query editor section below. Both versions used an isolated import of one copied WPILog.

~~~powershell
python run.py timing-original python timing_repro.py ../release/hawk-log-server.exe
python run_root.py timing-tests ../debug/deps/hawk_log_server-df8a80fc5b5a1e06.exe --test-threads=1 builder_scopes discovery_and_queries
python run.py timing-fixed python timing_repro.py ../debug/hawk-log-server.exe verify
python run.py timing-ui python timing_ui.py ../debug/hawk-log-server.exe
python run_root.py timing-all ../debug/deps/hawk_log_server-df8a80fc5b5a1e06.exe --test-threads=1
~~~

Both focused tests and all 20 native server tests passed. The five-field reproduction returned one timestamp for an explicit schema anchor and 32,107 distinct timestamps by default with a 100-row preview. HTTP and MCP generated identical default SQL. The three-field query exposed elapsed microseconds for both carried values. All three Edge scenarios passed, including schema ordering, removal of a selected timestamp field and elapsed time labels. Peak process commit was 482.87 MiB during import, 64.89 MiB during the fixed reproduction, 213.94 MiB in Edge and 49.71 MiB for the server tests. The repository-wide suite was not run.

## Query editor and MCP

December 17, 2026, Windows x64, working tree based on e503db23f1a274eb8053fcf7d6d0af324db5ca6a. Source inventory target/wpilib-comparison/editor-final-state.txt covers Cargo.toml, Cargo.lock, src, Rust tests and scripts/check_native_quack.py. Its SHA-256 is 0b11a25d5659f6bd18b9edc28d26ebf65331f1448b32d9c20d2ac7a6712c6c35. Release SHA-256 is 28410541720e572d3024ed6c80ba627d6ccc5f5391bbae2439fb1690292b5a86.

~~~powershell
cargo build --release --locked --features native-server --bin hawk-log-server -j 1
cargo test --locked --features native-server --bin hawk-log-server --no-run -j 1
cargo fmt --all -- --check
git diff --check
~~~

Ran the following separately under a 1,536 MiB Windows Job Object from target/wpilib-comparison. The local harness captured stdout, stderr and peak process commit for each label.

~~~powershell
python run.py editor-ui python editor_ui.py
python run.py editor-quack python ../../scripts/check_native_quack.py ../release/hawk-log-server.exe --extensions ../release/quack
python run.py editor-real python editor_real.py
python run.py editor-examples python example_release.py
python run_root.py editor-tests ../debug/deps/hawk_log_server-df8a80fc5b5a1e06.exe --test-threads=1
~~~

- All 20 native server tests passed at 52.19 MiB peak. They include the six recipe SQL fragments, a generated MCP preview, timing, types, gaps, carry, duplicate samples, unaligned sources and local access checks. The repository-wide suite was not run.
- Edge passed three editor scenarios and two example checks at 238.01 and 188.42 MiB peak. They cover a single log, two aligned recordings with the same field name, change timestamps, switching the first field, carrying and ages, preserving edited SQL, rejecting mixed sessions, removing fields and the 390 px layout.
- All six Quack checks passed at 50.97 MiB peak, including execution of the generated SQL and denial of writes and external reads.
- One Q42 regression on a disposable copy of the three-log benchmark passed at 43.27 MiB peak. HTTP and MCP generated identical SQL. The full summary agreed with the verified baseline for 1,352 current timestamps, 1,352 pairs, mean 4.23101333 W and peak 7.01230853 W.

## Aligned samples

December 17, 2026 on Windows x64, based on e503db23f1a274eb8053fcf7d6d0af324db5ca6a. The final inventory target/wpilib-comparison/samples-state.txt has SHA-256 3c334d0a5c137dfd954d0ad3ad46459706826ab1a86f5ec5eff6523a443fb90a. It covers Cargo.toml, Cargo.lock, src, the Rust tests and scripts/check_native_quack.py. The release used a temporary binary entry point including ../native_server/main.rs because the usual server executable was in use. Only the Rust regression fixture changed after the release build. Preview SHA-256 07793ef629cabb0b180398bd2d81acc6a5fb1e86aae7f19c52ed054a3b0a1383.

~~~powershell
cargo build --release --locked --features native-server --bin hawk-log-server-preview -j 1
cargo build --release --locked --features native-server --bin hawk-log-server -j 1
cargo fmt --all -- --check
cargo test --locked --features native-server --bin hawk-log-server --no-run -j 1
git diff --check
~~~

The following ran separately under a 1,536 MiB Windows Job Object from target/wpilib-comparison. Each label has captured output and a results.jsonl record.

~~~powershell
python run.py sample-single python example_one.py
python run.py sample-pair python example_pair.py
python run.py sample-ui python example_ui.py
python run.py sample-release python example_release.py
python run_root.py sample-tests ../debug/deps/hawk_log_server-df8a80fc5b5a1e06.exe --test-threads=1
~~~

- The existing server build ran the final SQL in isolated libraries. A copy of TXFOR E15 returned 100 source timestamps with null session times at 180.09 MiB peak. The MAREA Q5 pair returned 50 samples per recording in session order at 266.52 MiB peak.
- Edge exercised the preview at 207.67 MiB peak. Empty, single-log, edited SQL and paired-log cases passed. The unmatched recording was excluded from the paired results.
- After the original process exited, the standard release was rebuilt from the final sources. The same Edge check passed at 204.44 MiB peak. Release SHA-256 ffee1e0df0777a6d1c29dcbc0b41760ee66b4949bde3ed60fe1c1a9c036f25b3.
- All 19 server tests passed at 48.98 MiB peak, including the regression for an earlier recording that could fill the whole result. The full repository suite was not run.

## Local access and per-file session names

December 17, 2026 on Windows x64, based on e503db23f1a274eb8053fcf7d6d0af324db5ca6a. The native server and the shared authorization path changed. Focused tests cover direct loopback access, rejected origins, proxies and credentials, OAuth, Quack, uploads and the library browser. The full repository suite was not run.

The source inventory for the Rust checks is target/wpilib-comparison/local-rust-state.txt with SHA-256 3598d0f69c54d6274461aa0ffe9f8bb6fe8c3ec6e56617c955e97d8c2d920806. The release inventory is local-final-state.txt with SHA-256 43059b40e31a774e01d23e20af21109b26943ca8a3c11df495217f5a5e8f2ec9. The only difference is the empty library CSS fix. Both cover all source files, Cargo.toml, Cargo.lock, Rust tests and the Quack smoke test.

~~~powershell
cargo test --locked --features native-server --bin hawk-log-server --lib --test integration --no-run -j 1
cargo build --release --locked --features native-server --bin hawk-log-server -j 1
cargo fmt --all -- --check
git diff --check
~~~

The local coordinator ran the following from target/wpilib-comparison under separate 1,536 MiB Windows Job Objects. Each label has captured output and a results.jsonl record.

~~~powershell
python run_root.py local-lib ../debug/deps/hawk_scope-0f61b9f08d70bc5c.exe --test-threads=1 core::import::native::quack:: core::access:: server::
python run_root.py local-integration ../debug/deps/integration-bb94b06396aeecd8.exe --test-threads=1 --exact server::mcp_clients_sign_in_with_oauth_and_people_manage_tokens
python run_root.py local-bin ../debug/deps/hawk_log_server-df8a80fc5b5a1e06.exe --test-threads=1
python run.py local-debug-ui python local_debug.py fresh
python run.py local-fresh python local_browser.py fresh
python run.py local-protected python local_browser.py protected
python run.py local-explicit python local_browser.py explicit
python run.py local-quack python ../../scripts/check_native_quack.py ../release/hawk-log-server.exe --extensions ../release/quack
~~~

All 27 Rust tests passed. The library ran eight tests at 15.21 MiB peak, the integration binary ran one at 55.70 MiB and the server ran 18 at 48.89 MiB. The debug browser check passed and visual review showed an extra empty search panel. The release browser checks add an assertion that this panel stays hidden.

Release SHA-256 8e9bfc21ed60a5b54b505d366ebce698b51a5300451c6362c29799a380ed817b. All four release checks passed.

- Edge on a fresh data directory loaded the local library without credentials, including on reload. Direct requests without browser headers were denied. Peak process commit was 318.82 MiB.
- Edge with HAWK_NATIVE_TOKEN required sign-in by default and opened the library directly with --local. Peaks were 339.16 and 319.32 MiB respectively. All three browser cases verified per-file naming, automatic naming, batch default, removal, editing a failed upload, retry after a deliberate 503, queries, session edits and mobile width.
- Quack reached 50.85 MiB. Two authenticated readers and HTTP worked concurrently. Invalid credentials and disallowed SQL were rejected. Revoking one token left the other reader connected.

## Library browser and automatic timing

December 17, 2026 on Windows x64. The working tree is based on e503db23f1a274eb8053fcf7d6d0af324db5ca6a. The SHA-256 of target/wpilib-comparison/browser-final-state.txt is d2bb3e6dfbae5c3f78d99b2cf2f4f8d151f741653ea065216d4cd49f2e83b6a3. The inventory covers Cargo.toml, Cargo.lock, all source files, Rust tests and the Quack smoke test. This check covers the native server and shared clock logic. The full repository suite was not run.

The active Windows server kept its existing executable. A local preview manifest pointed at the same library and main.rs under the name hawk-log-server-preview, using a copy of the same lockfile.

~~~powershell
cargo test --locked --features native-server --bin hawk-log-server --lib --no-run -j 1
cargo build --manifest-path target/wpilib-comparison/preview/Cargo.toml --target-dir target --release --locked --features native-server --bin hawk-log-server-preview -j 1
cargo fmt --all -- --check
git diff --check
~~~

The following commands ran one at a time from target/wpilib-comparison. Each ran under a separate 1,536 MiB Windows Job Object. The local wrappers recorded commands, output, exit status and peak process memory in results.jsonl and the corresponding .out and .err files.

~~~powershell
python run_root.py browser-lib-final ../debug/deps/hawk_scope-0f61b9f08d70bc5c.exe --test-threads=1 core::import::native:: core::alignment::tests::
python run_root.py browser-bin-final ../debug/deps/hawk_log_server-df8a80fc5b5a1e06.exe --test-threads=1
python run.py browser-ui-final python browser_ui.py
python run.py browser-q5-final python browse_q5.py
python run.py browser-push-final python browse_push.py
~~~

The 10 library tests passed at 54.50 MiB peak and all 16 server tests passed at 48.62 MiB peak. Coverage includes duplicate uploads under a new name, exclusion of user-supplied clock offsets, unmatched logs, automatic recalculation and restore in reverse order. The first browser run revealed horizontal overflow at 390 pixels. The fix stacks table rows on small screens.

All three release checks passed on hawk-log-server-preview.exe, SHA-256 45a29c916038954607c7fafaabd665d02360b4dd5bc3dbc2fae58d514a1a9f0b.

- Edge at 1280 and 390 CSS pixels, 332.77 MiB peak. A paused request kept the whole queue visible. One simulated 503 left just that file to retry. Field searches at both scopes, typed sample SQL, saved notes, session filtering, session SQL and the mobile width assertion passed. Two tiny WPILogs aligned 100 µs apart.
- MAREA Q5, 265.76 MiB peak. Uploading the roboRIO Hoot first and the WPILog second without a session name produced one session. HTTP, MCP and SQL agreed on +33,942,416 µs for the Hoot and zero for the WPILog. Attempts to submit an offset were rejected.
- Offline and cloud, 135.41 MiB peak. Duplicate detection, restart, missing files, conflicts, all six SQL examples and backup restore with 163,669 samples passed.

## Earlier prototype with manually reviewed offsets

December 17, 2026 on Windows x64. Working tree based on e503db23f1a274eb8053fcf7d6d0af324db5ca6a. Source inventories in target/wpilib-comparison cover Cargo.toml, Cargo.lock, src, the Rust tests and scripts/check_native_quack.py. All hashes below are SHA-256.

- Final team-state.txt inventory 9283b1378aa34e6801a63d52d18b3a43a38e7769378e187511f708d66c729e67. Final release 19b0f1b84208f235e28549a3662cbfde8b8bfcb0362440690d42b4c963159712.
- Before the browser 401 message change, team-before-ui.txt inventory 3a39090366463a4b150b230e38d2d6f586b11e6664c4a79166b52f3cfb82fcc9. Release 869784b951418939f3aa261eee75aa37d17ebc0eee7b894b8e90ebb332c08e1f. Only index.html changed between these builds.

~~~powershell
cargo fmt --all -- --check
git diff --check
cargo test --locked --features native-server --bin hawk-log-server --lib --test integration --no-run -j 2
cargo build --release --locked --features native-server --bin hawk-log-server -j 2
~~~

The local coordinator ran each test binary and server probe under a separate 1,536 MiB Windows Job Object. Commands below are relative to target/wpilib-comparison. The wrappers retain results.jsonl and individual .out and .err files. The full repository suite was not run.

## Rust tests

~~~powershell
python run_root.py team-integration ../debug/deps/integration-bb94b06396aeecd8.exe --test-threads=1 alignment:: server::
python run_root.py team-candidates ../debug/deps/integration-bb94b06396aeecd8.exe --test-threads=2 alignment_candidates::
python run_root.py team-bin-final ../debug/deps/hawk_log_server-df8a80fc5b5a1e06.exe --test-threads=1
python run_root.py team-lib-final ../debug/deps/hawk_scope-0f61b9f08d70bc5c.exe --test-threads=1 core::import::native:: core::alignment::tests:: core::access:: server:: core::query::tests::checker_accepts_engine_syntax_and_rejects_everything_else
~~~

All 46 tests passed. An initial desktop corruption test missed its relative fixture in the wrapper directory and passed when run_root.py set the child working directory to the repository root.

| Test group | Passed | Failed | Peak process commit |
|---|---:|---:|---:|
| Shared clock and server integration | 9 | 0 | 105.79 MiB |
| Alignment candidates | 6 | 0 | 99.47 MiB |
| Native server | 15 | 0 | 48.96 MiB |
| Focused library | 16 | 0 | 53.43 MiB |

The first group includes OAuth consent, token management and clock estimation on the desktop service. Its integration executable a9cfa40552124f4da94384ef0bf93abf1aac61948a710dbcf471cac30712f03b predates extraction of the correlation scorer. The other groups used the pre-401 inventory after that extraction. The separate alignment candidate tests covered ambiguous matches, nonfinite inputs, stale reviews and cancellation. The native tests covered four independent readers, queued work, rejected writes, live revocation, team cookies, MCP, missing extensions, cloud transfer and alignment.

## Release workflows

~~~powershell
python run.py team-quack python ../../scripts/check_native_quack.py ../release/hawk-log-server.exe --extensions ../release/quack
python run.py team-push python team_push.py
python run.py team-q5 python team_q5.py
python run.py team-ui-final python clock_check.py
# Run this in a second shell while clock_check.py serves its two fixtures
node team_handlers.cjs
~~~

All four checks passed. All servers used temporary data and loopback connections. No live gateway, deployment or existing library was modified.

The first three probes used the pre-401 release.

- [Quack check](../scripts/check_native_quack.py), 51.29 MiB peak. Two DuckDB Python 2.0.0 clients used ATTACH while HTTP read the same Hoot. Wrong credentials, INSERT, DELETE, multiple statements and external reads were denied. Revoking one token blocked its open client's next query and its HTTP access. The second client remained connected.
- Offline and cloud, 134.35 MiB peak. A laptop retried uploads after restart. A second server received a synthetic Hoot and TXCMP2 Q42 WPILog copy, deduplicated retries and protected a conflicting cloud edit. All six browser example queries ran. Backup and restore rebuilt 163,669 samples with original raw names and match metadata.
- Q5, 264.43 MiB peak. The roboRIO Hoot and WPILog copies contained 1,271,010 and 1,228,819 samples. MCP and /align both found the known +33,942,416 µs offset using enable transitions. Maximum disagreement was 33,116 µs. Preview left both offsets blank. Applying saved the pair and repeating the stale apply returned 409. MCP and HTTP read back the same offsets.

The interactive browser attempt exposed a raw login error and expired during automation. The final check used the rebuilt server and the actual page JavaScript with stand-in form elements in Node. The new 401 message, automatic preview, matching timestamps and correlation all passed. Six overlapping samples gave a correlation of 1. The server independently confirmed the two saved offsets of −100 and 0 µs before shutdown. Server job peak was 36.03 MiB. The final rendered alignment flow was not verified interactively.
