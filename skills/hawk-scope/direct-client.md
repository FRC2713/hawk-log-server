# Native read-only analysis

Use this companion only for explicitly requested native DuckDB analysis. Normal
agent workflows use the bounded Hawk Scope helper. Close Hawk Scope before this
standalone recipe. Supply an existing library and matching runtime paths; never
probe by creating a library or installing extensions automatically.

The executable companion is `scripts/read_native.py`. It imports only Python
standard modules and ordinary `duckdb==2.0.0` / `_duckdb` (native commit d54cbbe3df).
It requires the preinstalled Windows runtime hashes embedded in the script:
DuckLake build 417a9117f5 and patched SQLite 3.54.1 with WAL support. Stock SQLite
and the DuckDB 1.4.0 shell are incompatible. Install the pinned files before going
offline; a version string alone is insufficient. Missing paths or mismatching
hashes fail explicitly. Other operating systems need separate release acceptance.

```powershell
python C:\work\skills\hawk-scope\scripts\read_native.py --library C:\data\prepared-library --runtime C:\delivery\app\runtime\windows_amd64
python C:\work\skills\hawk-scope\scripts\read_native.py --library C:\data\prepared-library --runtime C:\delivery\app\runtime\windows_amd64 --file C:\work\question.sql --max-rows 1000
```

The script disables automatic extension install/loading, loads explicit local
extensions and attaches `ducklake:sqlite:<existing catalog.sqlite>` as `analysis`
with `DATA_PATH '<existing data>'`, `AUTOMATIC_MIGRATION false`, and `READ_ONLY`.
It preflights metadata 18, payload layout 1, public contract/generator 4. Unsupported
versions fail without migration or registration. Archive 6 is the supported app
restore format; native clients do not restore archives.

Discovery and the supplied SQL run inside one BEGIN/COMMIT transaction. The JSON
includes durable `discovery.identities`, `columns`, `sessions`, `sources`,
`signal_fields` and `contract`; use their exact names and keys, never derive names
from labels. Multiple candidates require explicit selection. Query fully qualified
`analysis.observations.<published name>`, `analysis.epochs.<published name>` or
`analysis.signals.<published name>`;
the script also uses `USE analysis`, so the app's schema-qualified examples work.
Quote identifiers and literals correctly. See query-contract.md for the same raw,
session, comparison and mapped rename tasks, sparse nulls, carried values, origins
and per-epoch averages. Native discovery supplies bindings, not the
app's example JSON; adapt only the exact published identifiers and scope keys.

For a manual client, use an alias that differs from raw, telemetry, catalog,
epochs, observations, signals and discovery; those schema/catalog collisions
are unsupported by the pinned runtime. No Hawk Scope views, macros or UDFs need to
be registered. Native system catalogs enumerate the durable definitions.

A held transaction keeps its bindings, labels, mappings and data. After COMMIT a
new transaction observes committed changes in the same connection. Autocommit
queries can see different snapshots. After cancellation explicitly ROLLBACK before
reusing the connection; disconnect also releases it. Read-only attachment is a
usage contract, not a security boundary against a local file owner.

The script bounds returned rows and preserves integers/decimals as strings and
BLOBs as base64. It does not enforce Hawk Scope byte/time limits, cancellation,
history or reports. Native clients own those responsibilities. Keep stdout and the
exact SQL as independent evidence; do not claim an application run ID or history
record. For bounded agent execution and report generation use run_query.py.

Writers retain historical snapshots and data files for unregistered readers.
Storage may grow without a bound. Reset/destructive cleanup is refused; an app
lock or elapsed retention window does not prove all external readers are closed.
There is no force switch or upgrade path. Supported explicit repair preserves
versions/ownership and validates definitions; restore reconstructs into a new
staging directory and never overwrites a live library. Never remove library files
while clients are attached. Installed human/both-model acceptance remains a
separate release gate; helper fixtures are not model conversations.
