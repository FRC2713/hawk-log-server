import gzip
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import package_application as server


class ServerPackage(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.output = self.root / "release"
        self.binary = self.root / "hawk-log-server"
        self.binary.write_bytes(b"server")
        for name in ("LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md"):
            (self.root / name).write_text("notice")
        pins = {}
        for name in ("httpfs", "quack"):
            path = self.root / f"{name}.duckdb_extension"
            path.write_bytes(name.encode())
            pins[name] = server.digest(path)
        self.enterContext(patch.dict(server.EXTENSION_SHA256, linux_amd64=pins))
        self.enterContext(patch.object(server, "host_platform", return_value="linux_amd64"))
        self.enterContext(patch.object(server, "hoot_source_dir", return_value=self.root))
        self.download = self.enterContext(patch("urllib.request.urlopen"))

    def test_local_configuration_is_excluded(self):
        source = self.root / "deploy"
        for name in (*server.DEPLOY_FILES, "backup.env.bak", "wireguard.conf", "systemd/.env.local"):
            path = source / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("fixture")
        server.copy_deployment(source, self.output)
        self.assertEqual({p.relative_to(self.output).as_posix()
                          for p in self.output.rglob("*") if p.is_file()}, set(server.DEPLOY_FILES))

    def test_offline_release(self):
        (self.root / "extra.duckdb_extension").touch()
        server.package(self.binary, self.output, self.root)
        self.download.assert_not_called()
        manifest = json.loads((self.output / "package-manifest.json").read_text())
        self.assertEqual(manifest["duckdb_version"], "v2.0.0")
        self.assertEqual(manifest["platform"], "linux_amd64")
        files = manifest["files"]
        self.assertIn("licenses/hoot-polars/THIRD_PARTY_NOTICES.md", files)
        self.assertIn("licenses/duckdb.txt", files)
        self.assertIn("deploy/install.sh", files)
        self.assertEqual(files["hawk-log-server"], server.digest(self.binary))
        self.assertEqual({f for f in files if f.startswith("extensions/")}, {
            "extensions/httpfs.duckdb_extension", "extensions/quack.duckdb_extension",
        })
        for name, expected in files.items():
            self.assertEqual(server.digest(self.output / name), expected)
        with self.assertRaises(FileExistsError):
            server.package(self.binary, self.output, self.root)

    def test_bad_offline_pin_fails_without_download_or_partial_release(self):
        (self.root / "quack.duckdb_extension").write_bytes(b"bad")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch.*quack"):
            server.package(self.binary, self.output, self.root)
        self.download.assert_not_called()
        self.assertFalse(self.output.exists())

    def test_download_checks_decompressed_pin(self):
        self.download.side_effect = [io.BytesIO(gzip.compress(data)) for data in (b"httpfs", b"bad")]
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch.*quack"):
            server.package(self.binary, self.output)
        self.assertEqual([c.args[0].full_url for c in self.download.call_args_list], [
            f"https://extensions.duckdb.org/v2.0.0/linux_amd64/{name}.duckdb_extension.gz"
            for name in ("httpfs", "quack")
        ])
        self.assertFalse(self.output.exists())


if __name__ == "__main__":
    unittest.main()
