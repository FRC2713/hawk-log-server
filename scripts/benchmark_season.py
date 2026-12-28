"""Benchmark a disposable season under an external OS memory cap with DuckDB 2.0.0.

Use --folder for a copy of real logs or --matches for generated WPILogs.
Each client has a separate connection. Times include Quack on loopback.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from http.client import HTTPConnection
import json
from pathlib import Path
from statistics import median
from struct import pack
import subprocess
import tempfile
from threading import Barrier
from time import perf_counter
from urllib.parse import urlencode

import duckdb

from check_quack import clean_env, server


VOLTAGE = "/SystemStats/BatteryVoltage"


def synthetic(match, ticks):
    """Ten interleaved doubles at 100 Hz and recorded match metadata."""
    data = bytearray(b"WPILOG\x00\x01\0\0\0\0")

    def start(entry, name, kind):
        payload = pack("<BI", 0, entry)
        for text in (name.encode(), kind.encode(), b""):
            payload += pack("<I", len(text)) + text
        data.extend(pack("<BIIQ", 127, 0, len(payload), 0) + payload)

    event = f"BENCH{(match - 1) // 30 + 1}"
    number = (match - 1) % 30 + 1
    for entry, (name, kind, value) in enumerate([
        ("EventName", "string", event.encode()),
        ("MatchNumber", "int64", pack("<q", number)),
        ("MatchType", "int64", pack("<q", 2)),
    ], 11):
        start(entry, "/DriverStation/" + name, kind)
        data.extend(pack("<BIIQ", 127, entry, len(value), 1) + value)
    for entry in range(1, 11):
        start(entry, VOLTAGE if entry == 1 else f"/Motor/{entry}/Velocity", "double")
    for tick in range(ticks):
        timestamp = (tick + 1) * 10_000
        for entry in range(1, 11):
            value = (1200 - (tick + match) % 401) / 100 if entry == 1 else (tick * entry + match) % 5000
            data.extend(pack("<BIIQd", 127, entry, 8, timestamp, value))
    return f"{event}_Q{number}.wpilog", data


def literal(value):
    return "'" + value.replace("'", "''") + "'"


def receive(conn):
    response = conn.getresponse()
    body = response.read()
    if response.status != 200:
        raise RuntimeError(f"Request failed ({response.status}) {body[:300]!r}")
    return json.loads(body), perf_counter()


def report(label, times):
    if times:
        print(f"{label}: {len(times)} queries, median {median(times):.2f} ms, "
              f"max {max(times):.2f} ms", flush=True)
    else:
        print(f"{label}: 0 queries", flush=True)


def run(args, root):
    if args.folder:
        files = sorted((p for p in args.folder.rglob("*")
                        if p.is_file() and p.suffix.lower() in {".wpilog", ".hoot"}),
                       key=lambda p: (p.parent, p.suffix.lower() != ".wpilog", p.name))
        if not files:
            raise ValueError("No WPILog or Hoot files in the folder")
        for path in files:
            if path.stat().st_size > 128 * 1024 * 1024:
                raise ValueError(f"File exceeds the 128 MiB server limit: {path}")
        logs = ((p.name, p.read_bytes()) for p in files)
        total = len(files)
    else:
        total = args.matches
        logs = (synthetic(i, args.ticks) for i in range(1, total + 1))

    if not args.extensions and (args.exe.parent / "extensions").is_dir():
        args.extensions = args.exe.parent / "extensions"
    data = root / "library"
    token = json.loads(subprocess.check_output(
        [args.exe, "--data", data, "token", "create", "--name", "Season benchmark"], env=clean_env()))["secret"]
    with server(args.exe, data, args.extensions) as (port, uri), ExitStack() as stack:
        clients = []
        for i in range(args.clients):
            db = stack.enter_context(closing(duckdb.connect(config={
                "threads": 1, "memory_limit": "128MiB", "temp_directory": str(root / str(i)),
                "max_temp_directory_size": "64MiB", "autoinstall_known_extensions": False,
            })))
            for name in ("httpfs", "quack"):
                path = args.extensions / f"{name}.duckdb_extension" if args.extensions else None
                db.execute("LOAD " + (literal(path.resolve().as_posix()) if path else name))
            clients.append(db)

        def query(sql, db=clients[0]):
            return db.execute("FROM quack_query(?, ?, token=?)", [uri, sql, token]).fetchone()

        pool = stack.enter_context(ThreadPoolExecutor(max_workers=args.clients + 1))

        def simultaneous(sql, expected):
            ready = Barrier(args.clients)

            def timed(db):
                ready.wait(timeout=30)
                start = perf_counter()
                result = query(sql, db)
                end = perf_counter()
                if result != expected:
                    raise ValueError(f"Expected {expected}, got {result}")
                return (end - start) * 1000, start, end

            return list(pool.map(timed, clients))

        signal = args.signal or (None if args.folder else VOLTAGE)
        scoped = None
        sources = {}
        durations, overlapping = [], []
        finished_before_upload = 0
        for i, (filename, body) in enumerate(logs, 1):
            params = urlencode(dict(robot="Bench", team=2713, season=2026, filename=filename))
            with closing(HTTPConnection("127.0.0.1", port, timeout=300)) as conn:
                start = perf_counter()
                conn.request("POST", "/api/logs?" + params, body, {"Authorization": "Bearer " + token})
                pending = pool.submit(receive, conn)
                if i == 2:
                    with closing(HTTPConnection("127.0.0.1", port, timeout=30)) as browser:
                        browser.request("POST", "/api/catalog", b"", {"Authorization": "Bearer " + token})
                        catalog, checked = receive(browser)
                    visible = {r["source_id"] for r in catalog["recordings"].values()}
                    if not sources.keys() <= visible:
                        raise ValueError("Catalog lost a committed recording")
                reads = simultaneous(scoped, reference) if scoped else []
                receipt, end = pending.result()
                if i == 2:
                    print("Catalog visible", "during upload" if checked <= end else "after upload")
                overlapping.extend(ms for ms, began, _ in reads if began <= end)
                finished_before_upload += sum(finished <= end for _, _, finished in reads)
            durations.append(end - start)
            source = receipt["source_id"]
            count = receipt["observations"]
            if not args.folder and (count != args.ticks * 10 + 3 or receipt["duplicate"]):
                raise ValueError(f"Unexpected synthetic upload {receipt}")
            sources[source] = count
            if not scoped:
                if not signal:
                    found = query(f"SELECT name FROM records WHERE source_id={literal(source)} "
                                  "AND declared_type='double' AND isfinite(value_double) "
                                  "ORDER BY name LIMIT 1")
                    if found:
                        signal = found[0]
                if signal:
                    raw = (f"SELECT count(*), min(value_double), max(value_double) FROM records "
                           f"WHERE name={literal(signal)} AND declared_type='double' "
                           "AND isfinite(value_double)")
                    candidate = raw + f" AND source_id={literal(source)}"
                    reference = query(candidate)
                    if reference[0]:
                        scoped = candidate
                        simultaneous(scoped, reference)  # Warm up all clients.
            if i == 1 or i % 10 == 0 or i == total:
                print(f"Uploaded {i}/{total}, {sum(sources.values()):,} samples", flush=True)
        if not scoped:
            raise ValueError("No finite doubles for the selected signal")
        print(f"{len(sources)} recordings, {sum(durations):.2f} s uploading, "
              f"{args.clients} clients, signal {signal!r}")
        report("Scoped reads started during upload", overlapping)
        print(f"{finished_before_upload} finished before the upload response")
        catalog = query("SELECT count(*), sum(observations), count(DISTINCT session_id) FROM sources")
        if catalog[:2] != (len(sources), sum(sources.values())) or (not args.folder and catalog[2] != total):
            raise ValueError(f"Unexpected catalog totals {catalog}")
        full = query(raw)
        if not args.folder:
            # tick + match spans consecutive integers starting at 1.
            def expected_voltage(matches):
                last = args.ticks + matches - 1
                return (matches * args.ticks, (1200 - min(last, 400)) / 100,
                        12.0 if last >= 401 else 11.99)

            if full != expected_voltage(total) or reference != expected_voltage(1):
                raise ValueError(f"Unexpected voltage values {reference} / {full}")
        print(f"Scoped and season (count, min, max): {reference} / {full}")
        summary = (f"SELECT sum(finite_count), min(min_value), max(max_value) FROM signal_summaries "
                   f"WHERE name={literal(signal)} AND declared_type='double'")
        for label, sql, expected in [
            ("Scoped raw", scoped, reference), ("Season raw", raw, full),
            ("Season summary", summary, full),
        ]:
            simultaneous(sql, expected)
            times = [ms for _ in range(args.rounds) for ms, _, _ in simultaneous(sql, expected)]
            report(label, times)
    print(f"Database {(data / 'logs.duckdb').stat().st_size:,} bytes")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--extensions", type=Path)
    inputs = parser.add_mutually_exclusive_group(required=True)
    inputs.add_argument("--folder", type=Path)
    inputs.add_argument("--matches", type=int)
    parser.add_argument("--ticks", type=int, default=20_000)
    parser.add_argument("--signal", help="Double field name for real recordings")
    parser.add_argument("--clients", type=int, choices=range(1, 5), default=4)
    parser.add_argument("--rounds", type=int, default=5)
    args = parser.parse_args()
    if args.rounds < 1 or (args.matches is not None and args.matches < 1):
        parser.error("Use at least one round and one match")
    if not 1 <= args.ticks <= 399_999 or (args.signal and not args.folder):
        parser.error("Use 1 to 399999 ticks. --signal requires --folder.")
    with tempfile.TemporaryDirectory() as tmp:
        run(args, Path(tmp))
