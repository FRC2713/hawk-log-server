"""Independent ordinary DuckDB client gate; only disposable catalogs are used."""
import hashlib
import json
import tempfile
import subprocess
import sys
import sqlite3
import threading
from pathlib import Path

import duckdb
import _duckdb

ROOT = Path(__file__).resolve().parents[1]


def connect():
    conn = duckdb.connect(config={"allow_unsigned_extensions": "true"})
    conn.execute("SET autoinstall_known_extensions=false; SET autoload_known_extensions=false")
    for name in ("sqlite_scanner", "ducklake"):
        path = ROOT / "runtime/windows_amd64" / (name + ".duckdb_extension")
        conn.execute("LOAD '" + path.as_posix() + "'")
    return conn


def attach(conn, root, alias, readonly=False):
    if readonly and not (root / "catalog.sqlite").is_file():
        raise FileNotFoundError("Existing catalog.sqlite required; reads never create a library")
    conn.execute(f"ATTACH 'ducklake:sqlite:{root.as_posix()}/catalog.sqlite' AS {alias} "
                 f"(DATA_PATH '{root.as_posix()}/data', AUTOMATIC_MIGRATION false"
                 + (", READ_ONLY" if readonly else "") + ")")


def preflight(conn, alias):
    if conn.execute(f"SELECT schema_version FROM {alias}.catalog.library").fetchall() != [(18,)]:
        raise RuntimeError("Direct analytical access requires metadata schema 18; unsupported metadata is refused")
    if conn.execute(f"SELECT contract_version,generator_version FROM {alias}.discovery.contract").fetchall() != [(4, 4)]:
        raise RuntimeError("Incompatible raw SQL contract; use a compatible reader")


def main():
    paths = [Path(_duckdb.__file__), *sorted((ROOT / "runtime/windows_amd64").glob("*.duckdb_extension"))]
    print(json.dumps({str(p): hashlib.sha256(p.read_bytes()).hexdigest() for p in paths}), flush=True)
    with tempfile.TemporaryDirectory(prefix="external-raw-probe-") as directory:
        root = Path(directory)
        with sqlite3.connect(root / "catalog.sqlite") as sqlite:
            assert sqlite.execute("PRAGMA journal_mode=wal").fetchone() == ("wal",)
        sqlite.close()
        c = connect()
        print(c.execute("PRAGMA version").fetchall(), flush=True)
        attach(c, root, "lake")
        print(c.execute("SELECT * FROM sqlite_query('__ducklake_metadata_lake', 'SELECT sqlite_version(),sqlite_source_id()')").fetchall(), flush=True)
        c.execute("USE lake; CREATE SCHEMA raw; CREATE SCHEMA observations; CREATE SCHEMA telemetry; CREATE TABLE telemetry.payload(value BIGINT); INSERT INTO telemetry.payload VALUES (9007199254740993),(NULL),(9007199254740993)")
        c.execute("CREATE SCHEMA catalog; CREATE TABLE catalog.library(schema_version INTEGER); INSERT INTO catalog.library VALUES(8)")
        try:
            preflight(c, "lake")
        except RuntimeError as error:
            print("EXPECTED LEGACY PREFLIGHT:", error, flush=True)
        else:
            raise AssertionError("Legacy library accepted")
        for sql in ["CREATE VIEW raw.robot AS SELECT * FROM telemetry.payload", "CREATE VIEW observations.robot AS SELECT * FROM raw.robot"]:
            print(sql, flush=True)
            c.execute(sql)
        print(c.execute("SELECT schema_name,view_name,sql FROM duckdb_views() WHERE database_name='lake'").fetchall(), flush=True)
        c.close()
        before = (root / "catalog.sqlite").read_bytes()
        for alias in ("first_reader", "second_reader"):
            subprocess.run([sys.executable, __file__, "--read", str(root), alias], check=True)
        assert (root / "catalog.sqlite").read_bytes() == before
        c = connect()
        try:
            attach(c, root / "missing", "missing", True)
        except FileNotFoundError:
            pass
        else:
            raise AssertionError("Missing catalog accepted")
        assert not (root / "missing").exists()
        try:
            c.execute(f"ATTACH 'ducklake:sqlite:{root.as_posix()}/absent.sqlite' AS absent (AUTOMATIC_MIGRATION false, READ_ONLY)")
        except duckdb.Error as error:
            print("EXPECTED NATIVE MISSING PATH:", error, flush=True)
        else:
            raise AssertionError("Native read-only missing path accepted")
        assert not (root / "absent.sqlite").exists()
        c.close()
        for alias in ("raw", "telemetry"):
            c = connect()
            attach(c, root, alias, True)
            sql = f"SELECT * FROM {alias}.observations.robot"
            print(sql, flush=True)
            try:
                c.execute(sql).fetchall()
            except duckdb.BinderException as error:
                print("EXPECTED COLLISION LIMIT:", error, flush=True)
            else:
                raise AssertionError("Expected schema/catalog collision")
            c.close()
        reader = connect()
        attach(reader, root, "reader", True)
        reader.execute("BEGIN")
        assert reader.execute("SELECT count(*) FROM reader.observations.robot").fetchone() == (3,)
        writer = connect()
        attach(writer, root, "writer")
        writer.execute("USE writer; BEGIN; CREATE OR REPLACE VIEW raw.robot AS SELECT * FROM telemetry.payload WHERE value IS NOT NULL; ROLLBACK")
        assert writer.execute("SELECT count(*) FROM observations.robot").fetchone() == (3,)
        writer.execute("BEGIN; CREATE OR REPLACE VIEW raw.robot AS SELECT * FROM telemetry.payload WHERE value IS NOT NULL; COMMIT")
        assert reader.execute("SELECT count(*) FROM reader.observations.robot").fetchone() == (3,)
        reader.execute("COMMIT")
        assert reader.execute("SELECT count(*) FROM reader.observations.robot").fetchone() == (2,)
        writer.close()
        reader.close()
        print("PASS: fresh processes, alias limits, replacement, rollback, held snapshot and next transaction", flush=True)


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "--session":
        c = connect()
        attach(c, Path(sys.argv[2]), "external_reader", True)
        preflight(c, "external_reader")
        c.execute("USE external_reader")
        for line in sys.stdin:
            command = json.loads(line)
            if isinstance(command, dict) and command.get("action") == "interrupt":
                # Interrupt only the query. The caller must explicitly roll back its transaction.
                timer = threading.Timer(0.1, c.interrupt)
                timer.start()
                try:
                    c.execute("SELECT sum(a.i*b.i) FROM range(1000000000) a(i), range(1000000000) b(i)").fetchall()
                    raise AssertionError("Long query unexpectedly completed")
                except duckdb.InterruptException:
                    print(json.dumps({"interrupted": True, "rollback_performed": False}), flush=True)
                finally:
                    timer.cancel()
                    timer.join()
            else:
                result = c.execute(command)
                print(json.dumps(result.fetchall(), default=lambda b: {"hex": b.hex()}), flush=True)
        c.close()
    elif len(sys.argv) > 1 and sys.argv[1] == "--query":
        c = connect()
        attach(c, Path(sys.argv[2]), sys.argv[3], True)
        preflight(c, sys.argv[3])
        c.execute("USE " + sys.argv[3])
        result = c.execute(sys.stdin.read())
        print(json.dumps({"types": [str(d[1]) for d in result.description], "rows": result.fetchall()}, default=lambda b: {"hex": b.hex()}))
        c.close()
    elif len(sys.argv) > 1:
        c = connect()
        attach(c, Path(sys.argv[2]), sys.argv[3], True)
        assert c.execute(f"SELECT * FROM {sys.argv[3]}.observations.robot").fetchall() == [(9007199254740993,), (None,), (9007199254740993,)]
        c.close()
    else:
        main()
