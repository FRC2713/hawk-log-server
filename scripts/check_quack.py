"""Check a native release locally with DuckDB 2.0.0. Run under an OS memory cap."""
import argparse
import concurrent.futures
import contextlib
import http.client
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import tempfile
import time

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
def server(exe, data, extensions, max_connections=None):
    port = free_port()
    env = clean_env()
    args = [exe, "--data", data, "--port", "0", "--quack-port", str(port)]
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
            assert banner.startswith("Hawk log server http://127.0.0.1:"), banner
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


@contextlib.contextmanager
def proxy(nginx, release, root, origin, quack):
    if nginx is None:
        yield origin, quack
        return

    port = free_port()
    source = release if (release / "deploy").is_dir() else REPO
    snippet = (source / "deploy/nginx.conf").read_text(encoding="utf-8")
    assert snippet.count("listen ") == 1
    for deployed, local in [
        ("listen 10.88.0.2:8750;", f"listen 127.0.0.1:{port};"),
        ("allow 10.88.0.1;", "allow 127.0.0.1;"),
        ("127.0.0.1:8787", f"127.0.0.1:{origin}"),
        ("127.0.0.1:9494", f"127.0.0.1:{quack.rsplit(':', 1)[1]}"),
    ]:
        assert deployed in snippet, deployed
        snippet = snippet.replace(deployed, local)
    # Keep all nginx state under the disposable prefix, even on Linux builds
    # configured with absolute paths to system-wide log and cache directories.
    config = """daemon off;
pid nginx.pid;
error_log stderr;
events {}
http {
    access_log off;
    client_body_temp_path client_body;
    proxy_temp_path proxy;
    fastcgi_temp_path fastcgi;
    uwsgi_temp_path uwsgi;
    scgi_temp_path scgi;
""" + snippet + "\n}\n"
    (root / "nginx.conf").write_text(config, encoding="utf-8")
    (root / "logs").mkdir()
    binary = Path(shutil.which(nginx) or nginx).resolve()
    args = [binary, "-p", root.resolve().as_posix() + "/", "-c", "nginx.conf"]
    with subprocess.Popen(args, cwd=root) as proc:
        try:
            deadline = time.monotonic() + 10
            while proc.poll() is None and time.monotonic() < deadline:
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                        break
                except OSError:
                    time.sleep(0.05)
            else:
                raise RuntimeError(f"nginx did not start (exit code {proc.returncode})")
            yield port, f"quack:127.0.0.1:{port}"
        finally:
            if proc.poll() is None:
                try:
                    subprocess.run([*args, "-s", "quit"], cwd=root, check=True, timeout=5)
                    proc.wait(10)
                finally:
                    if proc.poll() is None:
                        proc.kill()
                        proc.wait()


def main(exe, extensions, root, nginx=None):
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

    def connection(port=None):
        return contextlib.closing(http.client.HTTPConnection("127.0.0.1", port or http_port, timeout=30))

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
        return db.execute("FROM quack_query(?, ?, token=?)", [uri, sql, secret]).fetchall()

    def rejected(f):
        try:
            f()
        except duckdb.Error as error:
            assert "auth" in str(error).lower(), str(error)
        else:
            raise AssertionError("Expected Quack access denial")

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
        server(exe, data, extensions) as (origin, quack),
        proxy(nginx, exe.parent, root, origin, quack) as (http_port, uri),
        client("a") as a, client("b") as b,
    ):
        with connection() as conn:
            conn.request("GET", "/health")
            health = json.loads(response(conn))
            assert health["status"] == "ok", health
            if os.environ.get("HAWK_SCOPE_REVISION"):
                assert health["revision"] == os.environ["HAWK_SCOPE_REVISION"], health
            conn.request("GET", "/")
            assert f'data-quack="{quack}"' in response(conn).decode()
        print("PASS health and advertised Quack address")
        if nginx:
            with connection() as conn:
                conn.request("GET", "/quack")
                response(conn, 405)
            with connection() as conn:
                conn.request("POST", "/%71uack", b"")
                response(conn, 404)
            print("PASS nginx restricts Quack to its exact POST route")
        post("/logs?robot=Test&session=Practice&filename=a.hoot", FIXTURE.read_bytes())
        rejected(lambda: remote(a, "SELECT 1", "incorrect-test-token"))
        print("PASS wrong credential denied")
        assert remote(a, "SELECT count(*) FROM records", alice["secret"]) == [(2,)]
        field = post("/query", "SELECT field_id FROM fields WHERE name='x'")["rows"][0][0]
        built = post("/build-query", json.dumps({"field_ids": [field]}))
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
        assert post("/query", "SELECT count(*) FROM knowledge")["rows"] == [["1"]]
        assert post("/query", "SELECT count(*) FROM sources")["rows"] == [["1"]]
        print("PASS SQL policy")

        # A second recording with a different logger label. Ask Hyper directly
        # for 100 Continue after it takes the writer. nginx sends it earlier.
        second = b"rio".ljust(64, b"\0") + FIXTURE.read_bytes()[64:]
        before = post("/catalog", b"")
        with connection(origin) as upload, concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            upload.request("POST", "/logs?robot=Test&session=Practice&filename=b.hoot",
                           headers={**headers, "Expect": "100-continue", "Content-Length": str(len(second))})
            with upload.sock.makefile("rb") as interim:
                status = interim.readline(128)
                assert status.startswith(b"HTTP/1.1 100 "), status
                http.client.parse_headers(interim)
            readers = [pool.submit(query, db) for db in (a, b)]
            assert post("/catalog", b"") == before
            assert post("/query", "SELECT count(*) FROM records")["rows"] == [["2"]]
            for result in readers:
                assert result.result() == [("x", 1.0), ("x", 2.0)]
            upload.send(second)
            receipt = json.loads(response(upload))
            assert not receipt["duplicate"] and receipt["observations"] == 2, receipt
        after = post("/catalog", b"")
        assert len(after["recordings"]) == len(after["entries"]) == 2
        assert after["recordings"][receipt["sha256"]]["source_id"] == receipt["source_id"]
        print("PASS concurrent HTTP and native readers during upload")
        summary = ("SELECT sum(finite_count), min(min_value), max(max_value) "
                   "FROM signal_summaries WHERE name='x'")
        assert remote(b, summary, bob["secret"]) == [(4, 1.0, 2.0)]
        rebuilt = post("/reprocess", json.dumps({"sha256": receipt["sha256"]}))
        assert rebuilt["source_id"] == receipt["source_id"]
        assert remote(b, summary, bob["secret"]) == [(4, 1.0, 2.0)]
        print("PASS updated signal summaries through Quack after import and reprocessing")
        token("revoke", "--id", alice["id"])
        rejected(lambda: query(a))
        post("/query", "SELECT 1", 401)
        assert query(b) == [("x", 1.0), ("x", 1.0), ("x", 2.0), ("x", 2.0)]
        print("PASS live revocation on both paths, other client still active")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--extensions", type=Path)
    parser.add_argument("--nginx", help="Exercise deploy/nginx.conf on loopback using this nginx executable")
    if not __debug__:
        parser.error("Run without -O so smoke checks are enabled")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        main(args.exe.resolve(), args.extensions, Path(tmp), args.nginx)
