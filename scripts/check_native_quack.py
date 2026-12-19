"""Exercise a locally built native server with DuckDB 2.0.0. Run under a memory cap."""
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

FIXTURE = Path(__file__).resolve().parents[1] / "tests/fixtures/synthetic-two-double.hoot"


@contextlib.contextmanager
def server(exe, data, extensions):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = {k:v for k,v in os.environ.items() if not k.startswith("HAWK_")}
    args = [exe, "--data", data, "--port", "0", "--quack-port", str(port)]
    if extensions:
        args.extend(["--quack-extensions", extensions])
    flags = subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0
    with subprocess.Popen(args, env=env, stdout=subprocess.PIPE, text=True, creationflags=flags) as proc:
        try:
            banner = proc.stdout.readline().strip()
            assert banner.startswith("Hawk log server http://127.0.0.1:"), banner
            yield int(banner.split(":")[-1]), f"quack:localhost:{port}"
        finally:
            if proc.poll() is None:
                proc.send_signal(signal.CTRL_BREAK_EVENT if os.name == "nt" else signal.SIGINT)
                try:
                    proc.wait(15)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    raise
            assert proc.returncode == 0, proc.returncode


def main(exe, extensions, root):
    data = root / "data"

    def token(*args):
        return json.loads(subprocess.check_output([exe, "--data", data, "token", *args]))

    alice = token("create", "--name", "Alice")
    bob = token("create", "--name", "Bob")

    def client(name):
        db = duckdb.connect(config={"threads": 2, "memory_limit": "128MiB",
            "temp_directory": str(root / name), "max_temp_directory_size": "64MiB",
            "autoinstall_known_extensions": False})
        for ext in ["httpfs", "quack"]:
            path = (extensions / f"{ext}.duckdb_extension").resolve().as_posix() if extensions else ext
            db.execute("LOAD '" + path.replace("'", "''") + "'")
        return db

    def post(path, body, expected=200):
        conn = http.client.HTTPConnection("127.0.0.1", http_port, timeout=30)
        try:
            conn.request("POST", path, body, {"Authorization": "Bearer " + alice["secret"]})
            res = conn.getresponse()
            raw = res.read()
            assert res.status == expected, (res.status, raw[:200])
            if expected == 200:
                return json.loads(raw)
        finally:
            conn.close()

    def remote(db, sql, secret):
        return db.execute("FROM quack_query(?, ?, token=?)", [uri, sql, secret]).fetchall()

    def rejected(f):
        try:
            f()
        except duckdb.Error as error:
            assert "auth" in str(error).lower(), str(error)
        else:
            raise AssertionError("Expected Quack access denial")

    with server(exe, data, extensions) as (http_port, uri), client("a") as a, client("b") as b:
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

        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            readers = [pool.submit(query, db) for db in (a, b)]
            assert post("/query", "SELECT count(*) FROM records")["rows"] == [["2"]]
            for result in readers:
                assert result.result() == [("x", 1.0), ("x", 2.0)]
        print("PASS concurrent HTTP and native readers")
        for sql in ["DELETE FROM source_files", "SELECT 1; DROP TABLE fields", "SELECT * FROM read_csv('x')"]:
            rejected(lambda: remote(a, sql, alice["secret"]))
        rejected(lambda: a.execute("INSERT INTO hawk.knowledge VALUES ('missing','unexpected')"))
        assert post("/query", "SELECT count(*) FROM knowledge")["rows"] == [["1"]]
        assert post("/query", "SELECT count(*) FROM sources")["rows"] == [["1"]]
        print("PASS SQL policy")
        token("revoke", "--id", alice["id"])
        rejected(lambda: query(a))
        post("/query", "SELECT 1", 401)
        assert len(query(b)) == 2
        print("PASS live revocation on both paths, other client still active")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--extensions", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        main(args.exe.resolve(), args.extensions, Path(tmp))
