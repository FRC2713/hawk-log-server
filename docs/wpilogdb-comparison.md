# Hawk Scope and wpilogdb on three TXCMP2 logs

December 17, 2026. Keep the shared library. Optimize query startup and expose narrow typed samples before replacing storage. A local analysis tool for WPILogs alone can be substantially simpler.

## Import

Three separate invocations per tool, adding one file at a time to a disposable database on Windows x64. Files were copied and scanned before timing. wpilogdb ran first each time. Hawk used one robot and a fresh session per file. Times are single wall-clock observations including process startup. Memory is peak process commit reported by a Windows Job Object, in MiB.

| File | Bytes | wpilogdb seconds / MiB | Hawk seconds / MiB |
|---|---:|---:|---:|
| Q42 | 5,275,648 | 0.567 / 55 | 4.464 / 172 |
| Q72 | 28,934,144 | 1.752 / 199 | 5.343 / 221 |
| Q67 | 33,161,216 | 1.641 / 210 | 3.962 / 228 |
| Total time | 67,371,008 | 3.961 | 13.768 |

Hawk robot creation took another 2.441 s. Repeating Q67 took 0.302 s and 1.501 s respectively. The former checks file attributes and the latter checks content. Neither the duplicate test nor the import test measures sustained batch throughput.

The wpilogdb database used 62,664,704 bytes. Hawk used 35,238,897 bytes of Parquet and 2,912,256 bytes of SQLite plus small history files and 67,371,008 bytes of managed originals. Keeping the same originals alongside wpilogdb would add those bytes there too.

## Query cost

DuckDB Python 2.0.0, four threads, 512 MiB engine limit and 256 MiB maximum spill. Each cell reports the median of seven executions after one warm-up in an open connection, including fetch. Each path ran in its own process. This compares query paths, including their different joins and planning costs. It does not compare CLI startup.

| Per-file query | wpilogdb | Hawk typed table joined to fields | Hawk observations view |
|---|---:|---:|---:|
| BatteryVoltage count, minimum, maximum and mean | 4.010 ms | 36.475 ms | 140.331 ms |
| Latest voltage at each BatteryCurrent sample using ASOF, then aggregate | 11.929 ms | 89.038 ms | 257.771 ms |

The second query joined on source and time, converting wpilogdb seconds to rounded microseconds. It returned count, minimum voltage, maximum and mean current times voltage. The narrow path also joined the source name registry. No forward-filled epoch averages were compared.

In fresh Hawk CLI processes SELECT 1 took 2.481 s, the narrow voltage query 2.921 s and the published version 2.773 s. These one-off timings suggest profiling initialization, snapshot validation and history before changing storage. They cannot apportion the overhead. wpilogdb sql wraps a SELECT and provides no spill limit option, so the timed query comparison above uses the same external client for both.

## Storage controls

Copied only source_id, field_id and value_double for all 2,179,191 Hawk rows, plus the field ID/name lookup, into new stores. Identical narrow SQL and timing method. No explicit order means the engine chose the physical order.

| Store | No explicit order | Ordered by field_id, source_id |
|---|---:|---:|
| Native DuckDB | 11.047 ms | 3.875 ms |
| DuckLake with SQLite | 29.866 ms | 20.329 ms |

These projections omit timestamps and other typed payloads. They are a diagnostic for the first query only. Sorting raised peak process commit during copy from 228 to 461 MiB for native and 118 to 466 MiB for DuckLake. Test a bounded per-file sort before adopting it.

## Correctness and scope

- All 1,633 shared file and field counts agreed. The 33 additional Hawk rows were 11 struct schema definitions per file. wpilogdb recorded 2,179,158 rows.
- All 16,559 voltage samples agreed exactly as multisets of source, rounded microseconds and double value. Both Hawk paths matched wpilogdb aggregates across 15,916 ASOF matches within 1e-12 relative tolerance.
- An explicit synthetic-two-double.hoot import into wpilogdb produced x values 1 and 2 at 937511 and 968018 microseconds. [Directory scans](https://github.com/tervay/wpilogdb/blob/v0.4.0/src/main.rs#L196-L205) skip Hoot. This does not establish real CTRE frame coverage or cross-clock alignment.
- The [decoder](https://github.com/tervay/wpilog2json/blob/v0.13.0/src/lib.rs#L891-L950) converts scalar integers to doubles. [Ingestion](https://github.com/tervay/wpilogdb/blob/v0.4.0/src/main.rs#L269-L294) maps nonfinite numbers to null and indexes first samples by registration order. Out-of-order first samples appear capable of indexing a missing slot. This was a code review finding, not a reproduced failure. The three inputs passed a registration-order preflight.
- Hawk already extracts event and match information. A game-period view is worth borrowing. Keep [sequence-aware tie handling](../src/core/publication.rs#L165), [clock alignment](../src/core/alignment.rs) and [versioned sync](../src/core/sync.rs#L1250). Replacing DuckLake also requires replacing change tracking, consistent exports and replica rewind.

## Evidence

Repository HEAD e503db23f1a274eb8053fcf7d6d0af324db5ca6a. Existing release executable, not rebuilt or independently mapped to a commit. No src or Cargo diff from 0a7aa91 to HEAD. SHA-256 hashes follow in input order.

~~~text
Hawk     7b171e506c0ca3163e9e18e0bd342b646f07d9eabcfbbb973c7a053617252b3f
v0.4.0   a81e29a691ba84eaf39922a67625c68fcce8088da8d836f573bb4df76f70ba9b
Q42      2bd9050b94d59fcbd118813f2ada33aec54f3da6a1796011613a6a14ee07ee4c
Q72      dc84266503b5fc219a558fa3dd89fab72e258f1a4733da4a93bfd42c485c0519
Q67      e8fb8b780f2d2942ecf1a9fae7d8dffa4d7ee8ceb54989a873d534bb45ca32de
~~~

Local evidence in target/wpilib-comparison includes results.jsonl with exact child arguments, times, exit codes and peaks, the Python scripts and per-run stdout and stderr. The 1,536 MiB job cap applied to each run separately. No spill files remained. The stock importers manage their own temporary storage. Hawk CLI caps query spill at 10 GiB. The installed DuckDB 1.4 CLI could not read the newer database. Preliminary SQL and harness errors are retained in the log and excluded from results.

Successful comparison commands from that directory, with the prepared files and robot. Each timing command ran eight executions. The two verification commands passed the count and sample comparisons above, two ASOF comparisons, one Hoot pair and ten timing output checks. No Cargo tests ran.

~~~powershell
foreach ($case in 'wp','narrow','wide') { python run.py warm$case python warm.py $case }
foreach ($case in 'native','ordered') { python run.py $case python control.py $case }
foreach ($case in 'plainlake','sortedlake') { python run.py $case python lake.py $case }
foreach ($case in 'wp','narrow','wide') { python run.py power$case python power.py $case }
python run.py check python check.py
python run.py verify python verify.py
~~~
