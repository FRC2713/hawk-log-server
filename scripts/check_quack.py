"""Check a native release locally with DuckDB 2.0.0. Run under an OS memory cap."""
import argparse
import concurrent.futures
import contextlib
import http.client
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile

import duckdb

REPO = Path(__file__).resolve().parents[1]
FIXTURE = REPO / "tests/fixtures/synthetic-two-double.hoot"


def clean_env():
    return {k: v for k, v in os.environ.items() if not k.startswith("HAWK_")}


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@contextlib.contextmanager
def server(exe, data, extensions, max_connections=None, team=None, wireguard=False):
    port = free_port()
    env = clean_env()
    args = [exe, "--data", data, "--port", "0"]
    if team:
        args.extend(["--bind", team])
        env.update(HAWK_LOG_PUBLIC_URL="https://logs.example.org", HAWK_LOG_SUITE_TEAM="T2713",
                   HAWK_LOG_SUITE_ISSUER="https://apps.example.org/", HAWK_LOG_QUACK_PORT=str(port),
                   HAWK_LOG_SUITE_PUBLIC_KEY=str(REPO / "tests/fixtures/suite/public-key.pem"))
        if wireguard:
            args.append("--quack-on-wireguard")
    else:
        args.extend(["--quack-port", str(port)])
    if max_connections is not None:
        args.extend(["--quack-connections", str(max_connections)])
    if extensions:
        args.extend(["--quack-extensions", extensions])
    elif (exe.parent / "extensions").is_dir():
        # The release must work without a developer's DuckDB extension cache.
        env.update(HOME=str(data), USERPROFILE=str(data))
    flags = subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0
    with subprocess.Popen(args, env=env, stdout=subprocess.PIPE, text=True, creationflags=flags) as proc:
        try:
            banner = proc.stdout.readline().strip()
            assert banner.startswith("Hawk Log Server http://127.0.0.1:"), banner
            yield int(banner.split(":")[-1]), f"quack:127.0.0.1:{port}"
        finally:
            if proc.poll() is None:
                try:
                    proc.send_signal(signal.CTRL_BREAK_EVENT if os.name == "nt" else signal.SIGTERM)
                    proc.wait(15)
                except (OSError, subprocess.TimeoutExpired):
                    if proc.poll() is None:
                        proc.kill()
                        proc.wait()
                    raise
            assert proc.returncode == 0, proc.returncode


def main(exe, extensions, root):
    data = root / "data"
    client_extensions = extensions or exe.parent / "extensions"

    def token(*args):
        return json.loads(subprocess.check_output(
            [exe, "--data", data, "token", *args], env=clean_env()))

    alice = token("create", "--name", "Alice")
    bob = token("create", "--name", "Bob")

    @contextlib.contextmanager
    def client(name):
        with duckdb.connect(config={"threads": 2, "memory_limit": "128MiB",
            "temp_directory": str(root / name), "max_temp_directory_size": "64MiB",
            "autoinstall_known_extensions": False}) as db:
            for ext in ["httpfs", "quack"]:
                path = client_extensions / f"{ext}.duckdb_extension"
                if extensions or client_extensions.is_dir():
                    db.execute("LOAD '" + path.resolve().as_posix().replace("'", "''") + "'")
                else:
                    db.execute("LOAD " + ext)
            yield db

    def connection(host="127.0.0.1"):
        return contextlib.closing(http.client.HTTPConnection(host, http_port, timeout=30))

    def response(conn, expected=200):
        res = conn.getresponse()
        raw = res.read()
        assert res.status == expected, (res.status, raw[:200])
        return raw

    headers = {"Authorization": "Bearer " + alice["secret"]}

    def post(path, body, expected=200):
        with connection() as conn:
            conn.request("POST", path, body, headers)
            raw = response(conn, expected)
            if expected == 200:
                return json.loads(raw)

    def remote(db, sql, secret):
        # The simulated tunnel address uses HTTP behind the public TLS endpoint.
        transport = ", disable_ssl=true" if uri.startswith(f"quack:{team}:") else ""
        return db.execute(f"FROM quack_query(?, ?, token=?{transport})", [uri, sql, secret]).fetchall()

    def rejected(f):
        try:
            f()
        except duckdb.Error as error:
            assert "auth" in str(error).lower(), str(error)
        else:
            raise AssertionError("Expected Quack access denial")

    # A second loopback address exercises the WireGuard listener without LAN access.
    team = "127.0.0.2"
    with server(exe, data, extensions, team=team) as (http_port, local):
        with connection(team) as conn:
            conn.request("GET", "/health")
            assert json.loads(response(conn))["status"] == "ok"
        with socket.socket() as probe:
            probe.settimeout(3)
            assert probe.connect_ex((team, int(local.rsplit(":", 1)[1]))) != 0
        print("PASS adding a team HTTP listener alone keeps Quack on loopback")

    with server(exe, data, extensions, team=team, wireguard=True) as (http_port, local), client("team") as db:
        for host in ("127.0.0.1", team):
            with connection(host) as conn:
                conn.request("GET", "/")
                assert 'data-quack="quack:logs.example.org:443"' in response(conn).decode()
                conn.request("POST", "/api/catalog", b"")
                response(conn, 401)
                conn.request("POST", "/api/catalog", b"", headers)
                assert json.loads(response(conn))["entries"] == []
                conn.request("POST", "/quack", b"", headers)
                response(conn, 404)
            uri = local.replace("127.0.0.1", host)
            rejected(lambda: remote(db, "SELECT 1", "incorrect-test-token"))
            assert remote(db, "SELECT count(*) FROM sources", alice["secret"]) == [(0,)]
        print("PASS authenticated HTTP and Quack on both addresses and public Quack discovery")

    # A persistent ATTACH holds the only slot. Confirm the second token works
    # before saturation and that rejection leaves the existing session usable.
    with (
        server(exe, data, extensions, max_connections=1) as (_, uri),
        client("first") as first, client("second") as second,
    ):
        assert remote(second, "SELECT 1", bob["secret"]) == [(1,)]
        first.execute(f"ATTACH '{uri}' AS hawk (TOKEN '{alice['secret']}')")
        try:
            remote(second, "SELECT 1", bob["secret"])
        except duckdb.IOException:
            pass
        else:
            raise AssertionError("Quack accepted a second connection at capacity")
        assert first.execute("SELECT count(*) FROM hawk.sources").fetchall() == [(0,)]
        print("PASS configured Quack connection limit")

    with (
        server(exe, data, extensions) as (http_port, uri),
        client("a") as a, client("b") as b,
    ):
        with connection() as conn:
            conn.request("GET", "/health")
            health = json.loads(response(conn))
            assert health["status"] == "ok", health
            if os.environ.get("HAWK_LOG_REVISION"):
                assert health["revision"] == os.environ["HAWK_LOG_REVISION"], health
            conn.request("GET", "/")
            assert f'data-quack="{uri}"' in response(conn).decode()
        print("PASS health and advertised Quack address")
        post("/api/logs?robot=Test&session=Practice&filename=a.hoot", FIXTURE.read_bytes())
        rejected(lambda: remote(a, "SELECT 1", "incorrect-test-token"))
        print("PASS wrong credential denied")
        assert remote(a, "SELECT count(*) FROM records", alice["secret"]) == [(2,)]
        field = post("/api/query", "SELECT field_id FROM fields WHERE name='x'")["rows"][0][0]
        built = post("/api/build-query", json.dumps({"field_ids": [field]}))
        assert remote(a, built["sql"], alice["secret"]) == [(937511, 1.0), (968018, 2.0)]
        print("PASS editor SQL through Quack")
        for db, user in [(a, alice), (b, bob)]:
            db.execute(f"""ATTACH '{uri}' AS hawk (TOKEN '{user["secret"]}')""")
        print("PASS two team credentials, direct query and ATTACH")

        def query(db):
            return db.execute("SELECT name, value_double FROM hawk.records ORDER BY source_time_us").fetchall()

        for sql in ["DELETE FROM source_files", "SELECT 1; DROP TABLE fields", "SELECT * FROM read_csv('x')"]:
            rejected(lambda: remote(a, sql, alice["secret"]))
        rejected(lambda: a.execute("INSERT INTO hawk.knowledge VALUES ('missing','unexpected')"))
        assert post("/api/query", "SELECT count(*) FROM knowledge")["rows"] == [["1"]]
        assert post("/api/query", "SELECT count(*) FROM sources")["rows"] == [["1"]]
        print("PASS SQL policy")

        # A second recording with a different logger label. Ask Hyper directly
        # for 100 Continue after it takes the writer.
        second = b"rio".ljust(64, b"\0") + FIXTURE.read_bytes()[64:]
        before = post("/api/catalog", b"")
        with connection() as upload, concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            upload.request("POST", "/api/logs?robot=Test&session=Practice&filename=b.hoot",
                           headers={**headers, "Expect": "100-continue", "Content-Length": str(len(second))})
            with upload.sock.makefile("rb") as interim:
                status = interim.readline(128)
                assert status.startswith(b"HTTP/1.1 100 "), status
                http.client.parse_headers(interim)
            readers = [pool.submit(query, db) for db in (a, b)]
            assert post("/api/catalog", b"") == before
            assert post("/api/query", "SELECT count(*) FROM records")["rows"] == [["2"]]
            for result in readers:
                assert result.result() == [("x", 1.0), ("x", 2.0)]
            upload.send(second)
            receipt = json.loads(response(upload))
            assert not receipt["duplicate"] and receipt["observations"] == 2, receipt
        after = post("/api/catalog", b"")
        assert len(after["recordings"]) == len(after["entries"]) == 2
        assert after["recordings"][receipt["sha256"]]["source_id"] == receipt["source_id"]
        print("PASS concurrent HTTP and native readers during upload")
        summary = ("SELECT sum(finite_count), min(min_value), max(max_value) "
                   "FROM signal_summaries WHERE name='x'")
        assert remote(b, summary, bob["secret"]) == [(4, 1.0, 2.0)]
        rebuilt = post("/api/reprocess", json.dumps({"sha256": receipt["sha256"]}))
        assert rebuilt["source_id"] == receipt["source_id"]
        assert remote(b, summary, bob["secret"]) == [(4, 1.0, 2.0)]
        print("PASS updated signal summaries through Quack after import and reprocessing")
        token("revoke", "--id", alice["id"])
        rejected(lambda: query(a))
        post("/api/query", "SELECT 1", 401)
        assert query(b) == [("x", 1.0), ("x", 1.0), ("x", 2.0), ("x", 2.0)]
        print("PASS live revocation on both paths, other client still active")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--extensions", type=Path)
    if not __debug__:
        parser.error("Run without -O so smoke checks are enabled")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        main(args.exe.resolve(), args.extensions, Path(tmp))
