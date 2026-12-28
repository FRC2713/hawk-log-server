"""Smoke-test a packaged log server with a disposable log library."""
import argparse
import http.client
import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import subprocess
import tempfile
from contextlib import contextmanager

FIXTURES = Path(__file__).resolve().parents[1] / "tests/fixtures"


@contextmanager
def running(app, data, env):
    flags = subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0
    process = subprocess.Popen(
        [app, "--data", data, "--port", "0"], cwd=data.parent, env=env,
        creationflags=flags, stdout=subprocess.PIPE, text=True,
    )
    try:
        message = process.stdout.readline().strip()
        assert message.startswith("Hawk Log Server http://127.0.0.1:"), message
        port = int(message.rsplit(":", 1)[1])

        def request(path, body=None, expected=200, *, token=None, browser=False):
            headers = {"Authorization": "Bearer " + token} if token else {}
            if browser:
                headers.update({"Origin": f"http://127.0.0.1:{port}", "X-Hawk-Log-Server": "browser"})
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=15)
            try:
                conn.request("GET" if body is None else "POST", path, body, headers)
                response = conn.getresponse()
                payload = response.read()
                assert response.status == expected, (path, response.status, payload[:150])
                return payload
            finally:
                conn.close()

        yield request
    finally:
        if process.poll() is None:
            process.send_signal(signal.CTRL_BREAK_EVENT if os.name == "nt" else signal.SIGTERM)
            try:
                process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                raise
        assert process.returncode == 0, process.returncode


def backup_to_local_remote(app, data, env):
    """Use rclone's local backend with the same layout as the nightly R2 job."""
    root = data.parent
    remote = root / "remote"
    state = root / "state"
    state.mkdir()
    settings = dict(env, HAWK_LOG_DATA=str(data), HAWK_LOG_BACKUP_STAGING=str(root / "staging"),
                    HAWK_LOG_BACKUP_REMOTE=str(remote), RUNTIME_DIRECTORY=str(state),
                    RCLONE_CONFIG=os.devnull)
    script = app.parent / "deploy/backup.sh"
    try:
        for action in ("snapshot", "upload"):
            subprocess.run([script, action], env=settings, check=True)
    finally:
        subprocess.run([script, "cleanup"], env=settings, check=True)
    assert not any((root / "staging").iterdir())
    stamp, = (remote / "snapshots").iterdir()
    assert (stamp / "COMPLETE").read_text().strip() == stamp.name
    assert not (stamp / "originals").exists()
    backup = root / "download"
    shutil.copytree(remote / "originals", backup / "originals")
    shutil.copy2(stamp / "manifest.json", backup)
    return backup


def check(package, revision, check_remote):
    app = package.resolve() / ("hawk-log-server.exe" if os.name == "nt" else "hawk-log-server")
    env = {k: v for k, v in os.environ.items() if not k.startswith("HAWK_")}
    token = secrets.token_hex(24)
    with tempfile.TemporaryDirectory() as tmp:
        data = Path(tmp) / "logs"
        backup = Path(tmp) / "backup"
        restored = Path(tmp) / "restored"
        version = subprocess.check_output([app, "--version"], text=True, env=env)
        assert version.startswith("hawk-log-server "), version
        unsafe = subprocess.run(
            [app, "--data", data, "--bind", "192.0.2.1"], env=env, timeout=10,
            capture_output=True, text=True,
        )
        assert unsafe.returncode and "Suite sign-in" in unsafe.stderr, unsafe.stderr
        with running(app, data, env) as request:
            home = request("/")
            assert b'data-mode="local"' in home
            assert b"<title>Hawk Log Server</title>" in home
            assert (data / "logs.duckdb").is_file()
            assert json.loads(request("/api/catalog", b"", browser=True))["entries"] == []
            assert b"Unknown log server endpoint" in request("/api/unknown", b"", 404, browser=True)
            assert b"Page not found" in request("/missing-page", expected=404)
            request("/catalog", b"", 404, browser=True)
            request("/api/catalog", b"", 401)
            request("/manifest", b"[]", 401, browser=True)

        env.update(HAWK_LOG_TOKEN=token, HAWK_LOG_PUBLIC_URL="https://logs.test",
                   HAWK_LOG_SUITE_ISSUER="https://apps.suite.test/", HAWK_LOG_SUITE_TEAM="TTEST",
                   HAWK_LOG_SUITE_PUBLIC_KEY=str(FIXTURES / "suite/public-key.pem"))
        with running(app, data, env) as request:
            assert b'data-mode="team"' in request("/")
            metadata = json.loads(request("/.well-known/oauth-protected-resource"))
            assert metadata["resource_name"] == "Hawk Log Server"
            request("/api/catalog", b"", 401, browser=True)
            assert json.loads(request("/health")) == {"status": "ok", "revision": revision}
            for asset in ("/", "/console.css", "/console.js", "/logs.js", "/preview.mjs"):
                assert request(asset)
            request("/api/catalog", b"", 401)
            request("/mcp", b"{}", 401)
            request("/manifest", b"[]", 401)
            assert json.loads(request("/manifest", b"[]", token=token)) == []
            upload = request("/api/logs?robot=Smoke&season=2026&team=2713&filename=test.hoot",
                             (FIXTURES / "synthetic-two-double.hoot").read_bytes(), token=token)
            receipt = json.loads(upload)
            assert receipt["observations"] == 2
            payload = json.dumps({"sha256": receipt["sha256"]}).encode()
            request("/api/reprocess", payload, 401)
            assert json.loads(request("/api/reprocess", payload, token=token)) == receipt
            catalog = json.loads(request("/api/catalog", b"", token=token))
            assert len(catalog["entries"]) == 1
            preview = json.dumps({"revision": catalog["revision"], "hashes": [receipt["sha256"]],
                                  "robot": "Practice", "apply": False}).encode()
            request("/api/move-logs", preview, 401)
            groups = json.loads(request("/api/move-logs", preview, token=token))
            assert len(groups) == 1 and groups[0]["hashes"] == [receipt["sha256"]]
            info = catalog["recordings"][receipt["sha256"]]
            assert info["decoder_revision"] == info["current_revision"]
            assert info["alignment_warning"] == "Single recording"

        subprocess.run([app, "--data", data, "--backup-to", backup], env=env, check=True)
        if check_remote:
            downloaded = backup_to_local_remote(app, data, env)
            assert json.loads((backup / "manifest.json").read_bytes()) == json.loads(
                (downloaded / "manifest.json").read_bytes())
            backup = downloaded
        subprocess.run([app, "--data", restored, "--restore-from", backup], env=env, check=True)
        with running(app, restored, env) as request:
            assert json.loads(request("/api/catalog", b"", token=token))["entries"] == catalog["entries"]
            query = b"SELECT value_double FROM records ORDER BY source_time_us"
            assert json.loads(request("/api/query", query, token=token))["rows"] == [[1.0], [2.0]]
    print("Packaged server passed local and team access, console, API, shutdown and restore checks.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", type=Path)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--check-remote", action="store_true")
    args = parser.parse_args()
    check(args.package, args.revision, args.check_remote)
