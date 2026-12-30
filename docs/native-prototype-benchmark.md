## Earlier prototype measurements on December 17, 2026

These results describe the earlier native_server example before the persistent catalog and separate reader were added. Recheck timings before using them to estimate production capacity. The historical build commands and paths below refer to that example.

The [original comparison](wpilogdb-comparison.md) identifies the three TXCMP2 logs, the other binaries and the baseline methodology. On the same machine, a local HTTP client uploaded the same copies one at a time, restarting the server between files. Upload time starts with the request and ends at the receipt. This includes loopback transfer, hashing, decoding, storing the original and committing. It excludes reading the client file, server startup and shutdown. Earlier CLI timings include process startup. Each import was measured once. This is a small warm-filesystem trial.

| Log | Upload | Duplicate | Peak process commit for entire run |
|---|---:|---:|---:|
| Q42 | 0.337 s | 0.028 s | 129 MiB |
| Q72 | 1.788 s | 0.122 s | 224 MiB |
| Q67 | 1.978 s | 0.152 s | 235 MiB |

Total upload time was 4.103 s. Server startup took 0.33–0.72 s. The database after shutdown was 60,829,696 bytes, plus 67,371,008 bytes of managed originals. All 1,666 per-file field counts and all 16,559 battery voltage samples matched Hawk exactly, including source ID and microsecond timestamp. The two-signal aggregates matched within 1e-12 relative tolerance across 15,916 ASOF pairs.

| Query over all three logs | Prototype via HTTP | Prototype direct | Hawk observations direct | wpilogdb direct |
|---|---:|---:|---:|---:|
| Voltage summary | 9.505 ms | 5.658 ms | 140.331 ms | 4.010 ms |
| Current and voltage ASOF | 24.318 ms | 17.557 ms | 257.771 ms | 11.929 ms |

Medians of seven runs after one warm-up. Direct means DuckDB Python 2.0.0 against each store with four threads, 512 MiB engine memory and 256 MiB maximum spill. HTTP includes SQL validation, execution and JSON delivery on a persistent loopback connection. SELECT 1 took 2.62 ms over HTTP.

### Mixed recordings

A separate MAREA Q5 session used the [previously measured](real-log-facts.md#alignment) +33,942,416 µs offset for both Hoot files and zero for WPILog. Both Hoot buses agreed on all nine recorded RobotEnable transitions. Three had corresponding WPILog enable transitions. Their absolute differences were 3,183, 33,116 and 0 µs. This checks applying a known offset. The prototype did not estimate it. The teleop voltage query returned 6.611571533203125 V for Q5.

| Q5 recording | Observations | HTTP upload | Peak process commit |
|---|---:|---:|---:|
| roboRIO Hoot | 1,271,010 | 1.95 s | 148 MiB |
| WPILog | 1,228,819 | 2.36 s | 243 MiB |
| CANivore Hoot | 34,470,490 | 48.08 s | 462 MiB |

A 48-second upload blocks all other operations here. The [current executable](native-server.md) adds separate readers and clock estimation. Upload-only clients can keep a local retry queue without replicating the catalog. They would still need a reachable server for analysis.

### Verification record

Local working tree based on e503db23f1a274eb8053fcf7d6d0af324db5ca6a with the prototype changes. SHA-256 prefixes for the tested files are 2f8d5b708d17 (native.rs), 04d4bf04655c (schema.sql), 982a48e37135 (query.rs), 6a7b47995c15 (example main.rs) and 4c541c0dab82 (example tests.rs). The TXCMP2 executable was b9ba348b0352. After a singular/plural correction in the HTML only, the rebuilt executable f1d42992029e ran the Hoot and mixed checks. No database logic changed.

~~~powershell
cargo build --release --locked --features native-prototype --example native_server
cargo test --locked --release --features native-prototype --example native_server --no-run
cargo test --locked --features native-prototype --lib --no-run
~~~

The following commands ran from target/wpilib-comparison using the local Windows Job Object wrapper with a 1,536 MiB limit. The scripts and raw outputs are local experiment artifacts. The example binary native_server-594686228fd49f89.exe ran with --test-threads=1. Five example tests passed after correcting the ambiguous period start column in the test and browser example. All four selected shared query tests passed. The full suite was not run.

~~~powershell
python run.py native-tests2 python tests.py example
python run.py shared-query ../debug/deps/hawk_scope-3f614a62ca526c0a.exe --test-threads=1 core::query::tests::checker_accepts_engine_syntax_and_rejects_everything_else core::query::tests::historical_memory_relations_are_not_synthesized core::query::tests::filled_values_preserve_nested_null_payloads core::query::tests::durable_raw_preserves_sparse_rows_and_held_snapshot
foreach ($i in 0..2) { python run.py server$i python probe.py bench-native $i }
python run.py direct python direct.py
python run.py native-ui python ui.py
foreach ($i in 0..3) { python run.py mixed$i python mixed.py $i }
python run.py q5edges python alignment.py
~~~

The browser smoke check displayed the synthetic Hoot file with two observations. All five SQL examples executed over HTTP. The initial Q5 check assumed four total Hoot transitions. The complete data showed nine on each bus, so the corrected check compares all nine across buses and the three shared transitions against WPILog. All servers stopped and no spill files remained.
