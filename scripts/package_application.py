"""Assemble a relocatable application directory from an already-built binary.

Build the binary first. Pass --extensions to package without downloading.
The destination must be new, so an existing installation is never overwritten.
"""
import argparse
import gzip
import hashlib
import json
import os
import platform
import shutil
import subprocess
import tempfile
import urllib.request
from pathlib import Path
from hoot_dependency import hoot_source_dir

ROOT = Path(__file__).resolve().parents[1]
PLATFORMS = {
    ("Windows", "AMD64"): "windows_amd64",
    ("Linux", "x86_64"): "linux_amd64",
    ("Darwin", "arm64"): "osx_arm64",
}


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def windows_crt():
    vswhere = Path(os.environ["ProgramFiles(x86)"]) / "Microsoft Visual Studio/Installer/vswhere.exe"
    installation = subprocess.check_output(
        [str(vswhere), "-latest", "-products", "*", "-requires",
         "Microsoft.VisualStudio.Component.VC.Tools.x86.x64", "-property", "installationPath"],
        text=True,
    ).strip()
    choices = list((Path(installation) / "VC/Redist/MSVC").glob("*/x64/Microsoft.VC143.CRT"))
    if not choices:
        raise RuntimeError("Visual C++ x64 redistributable files missing; provide --crt-dir")
    return max(choices, key=lambda path: tuple(int(part) for part in path.parents[1].name.split(".")))


DUCKDB_VERSION = "v2.0.0"
# Never ship local service credentials, backup files or tunnel keys.
DEPLOY_FILES = (
    "README.md", "backup.env.example", "serve.env.example",
    "backup.sh", "install.sh", "link.sh", "update.sh",
    "nginx.conf", "nginx-wireguard.conf",
    "systemd/hawk-log-server.service", "systemd/hawk-log-server-backup.service",
    "systemd/hawk-log-server-backup.timer",
)
# Hash the signed, uncompressed files so offline inputs use the same pins as downloads.
EXTENSION_SHA256 = {
    "linux_amd64": {
        "httpfs": "77e6c429aa04f25da7962572f12b19113e0ce46080fa1365ad66017aadcdb68d",
        "quack": "9c893bd543ec2c5253d0c47d5614f90a1bfa1791c735dc6bbcea4e8bd3811a97",
    },
    "windows_amd64": {
        "httpfs": "fc9bca12ff438f944c7d08ec424fce0d09e6b04379502ac9a7d8ee53df8a15c6",
        "quack": "aa9c5edc0aa67a4afbd512cdff6667919837d23d6b39fb41c66e82dbf48c6b67",
    },
    "osx_arm64": {
        "httpfs": "c2d72a98ad081bf4d62c908b8d9f60b70ab1b83faa9141fc7e7d53526658761d",
        "quack": "ef547f01cb30412aa6dbade59bdd5254ed897ba4f113a1700e3e01e00a747935",
    },
}


def bundle_extensions(destination, target, source):
    destination.mkdir()
    for name, expected in EXTENSION_SHA256[target].items():
        path = destination / f"{name}.duckdb_extension"
        if source is None:
            url = f"https://extensions.duckdb.org/{DUCKDB_VERSION}/{target}/{path.name}.gz"
            request = urllib.request.Request(url, headers={"User-Agent": "Hawk-Log-Server DuckDB extension packager"})
            with urllib.request.urlopen(request, timeout=90) as response:
                with gzip.GzipFile(fileobj=response) as stream, path.open("wb") as output:
                    shutil.copyfileobj(stream, output)
        else:
            shutil.copyfile(source / path.name, path)
        if digest(path) != expected:
            raise ValueError(f"SHA-256 mismatch for {DUCKDB_VERSION} {target} {path.name}")


def copy_deployment(source, destination):
    for name in DEPLOY_FILES:
        path = destination / name
        path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source / name, path)
        path.chmod(0o755 if path.suffix == ".sh" else 0o644)


def host_platform():
    target = PLATFORMS.get((platform.system(), platform.machine()))
    if target is None:
        raise RuntimeError(f"Unsupported package host: {platform.system()} {platform.machine()}")
    return target


def crt_files(target, crt_dir):
    crt_files = []
    if target == "windows_amd64":
        crt = crt_dir or windows_crt()
        crt_files = list(crt.glob("*.dll"))
        for name in ("msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"):
            if name not in {path.name.lower() for path in crt_files}:
                raise RuntimeError(f"Missing Windows runtime dependency: {crt / name}")
    return crt_files


def copy_hoot_notices(hoot_source, output):
    notices = output / "licenses" / "hoot-polars"
    notices.mkdir(parents=True)
    for name in ["LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md"]:
        shutil.copy2(hoot_source / name, notices / name)


def copy_guide(output, revision):
    guide = (ROOT / "README.md").read_text(encoding="utf-8")
    for directory in ("src", "tests", "evals"):
        guide = guide.replace(f"]({directory}/", f"](https://github.com/FRC2713/hawk-log-server/blob/{revision}/{directory}/")
    (output / "README.md").write_text(guide, encoding="utf-8")


def write_manifest(output, target, revision):
    files = {path.relative_to(output).as_posix(): digest(path)
             for path in sorted(output.rglob("*")) if path.is_file()}
    (output / "package-manifest.json").write_text(json.dumps({
        "platform": target,
        "duckdb_version": DUCKDB_VERSION,
        "packaging_source_revision": revision,
        "files": files,
    }, indent=2) + "\n", encoding="utf-8")


def package(binary, output, extensions=None, crt_dir=None):
    if output.exists():
        raise FileExistsError(output)
    binary = binary.resolve(strict=True)
    target = host_platform()
    dependencies = crt_files(target, crt_dir)
    hoot_source = hoot_source_dir()
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        stage = Path(temporary) / "server"
        stage.mkdir()
        executable = "hawk-log-server.exe" if target == "windows_amd64" else "hawk-log-server"
        if binary.name != executable:
            raise ValueError(f"Provide the {executable} executable for this platform")
        shutil.copy2(binary, stage / executable)
        for path in dependencies:
            shutil.copy2(path, stage)
        bundle_extensions(stage / "extensions", target, extensions)
        copy_hoot_notices(hoot_source, stage)
        shutil.copy2(ROOT / "scripts/package_duckdb_notices.txt", stage / "licenses/duckdb.txt")
        copy_guide(stage, revision)
        copy_deployment(ROOT / "deploy", stage / "deploy")
        write_manifest(stage, target, revision)
        stage.rename(output)
    return output


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True, help="Built hawk-log-server executable")
    parser.add_argument("--output", type=Path, required=True, help="New server directory")
    parser.add_argument("--extensions", type=Path,
                        help="Use local httpfs and quack .duckdb_extension files without downloading")
    parser.add_argument("--crt-dir", type=Path, help="Windows x64 Microsoft.VC143.CRT directory")
    print(package(**vars(parser.parse_args())))
