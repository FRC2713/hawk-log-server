"""Assemble a relocatable application directory from an already-built binary.

Build the binary first. Desktop packages also need package_runtime.py. No download or build occurs here.
The destination must be new, so an existing installation is never overwritten.
"""
import argparse
import hashlib
import json
import os
import platform
import shutil
import subprocess
from pathlib import Path
from package_agent_skills import source_state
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True, help="Built executable")
    parser.add_argument("--output", type=Path, required=True, help="New application directory")
    parser.add_argument("--crt-dir", type=Path, help="Windows x64 Microsoft.VC143.CRT directory")
    parser.add_argument("--include-deploy", action="store_true",
                        help="Package the native log server with systemd units and deployment scripts")
    parser.add_argument('--build-evidence', type=Path, help='Build record identifying this executable (separate from packaging source)')
    args = parser.parse_args()
    target = PLATFORMS.get((platform.system(), platform.machine()))
    if target is None:
        raise RuntimeError(f"Unsupported package host: {platform.system()} {platform.machine()}")
    binary = args.binary.resolve(strict=True)
    build = json.loads(args.build_evidence.read_text(encoding='utf-8')) if args.build_evidence else None
    if build is not None and build.get('executable_sha256') != digest(binary):
        raise ValueError('Build evidence executable hash mismatch')
    runtime = ROOT / "runtime" / target
    if args.include_deploy:
        if binary.stem != "hawk-log-server":
            raise ValueError("Deployment packages require hawk-log-server")
    else:
        manifest = json.loads((runtime / "manifest.json").read_text())
        if manifest["platform"] != target:
            raise RuntimeError("Runtime manifest platform does not match package host")
        required = ["ducklake.duckdb_extension", "sqlite_scanner.duckdb_extension"]
        for name in required:
            if digest(runtime / name) != manifest["extensions"][name]:
                raise RuntimeError(f"Runtime hash mismatch: {name}; rerun package_runtime.py")
    crt_files = []
    if platform.system() == "Windows":
        crt = args.crt_dir or windows_crt()
        crt_files = list(crt.glob("*.dll"))
        for name in ("msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"):
            if name not in {path.name.lower() for path in crt_files}:
                raise RuntimeError(f"Missing Windows runtime dependency: {crt / name}")
    hoot_source = hoot_source_dir()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    if args.include_deploy:
        shutil.copy2(binary, output / binary.name)
        (output / "docs").mkdir()
        guide = (ROOT / "docs/native-server.md").read_text(encoding="utf-8")
        revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
        guide = guide.replace("](../", f"](https://github.com/FRC2713/hawk-scope/blob/{revision}/")
        (output / "docs/native-server.md").write_text(guide, encoding="utf-8")
        (output / "README.md").write_text(
            "# Hawk log server\n\n[Install the service](deploy/README.md) or "
            "[start a local library](docs/native-server.md).\n", encoding="utf-8")
    else:
        shutil.copy2(binary, output / ("hawk-scope.exe" if platform.system() == "Windows" else "hawk-scope"))
        packaged_runtime = output / "runtime" / target
        packaged_runtime.mkdir(parents=True)
        for name in [*required, "manifest.json"]:
            shutil.copy2(runtime / name, packaged_runtime / name)
        shutil.copy2(ROOT / "README.md", output / "README.md")
        shutil.copytree(ROOT / "skills" / "hawk-scope", output / "skills" / "hawk-scope",
                        ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))
    for path in crt_files:
        shutil.copy2(path, output / path.name)
    notices = output / "licenses" / "hoot-polars"
    notices.mkdir(parents=True)
    for name in ["LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md"]:
        shutil.copy2(hoot_source / name, notices / name)
    if args.include_deploy:
        shutil.copytree(ROOT / "deploy", output / "deploy")
        for script in (output / "deploy").glob("*.sh"):
            script.chmod(0o755)
    if platform.system() == "Windows" and not args.include_deploy:
        (output / "verification").mkdir()
        for name in ["synthetic-two-double.hoot", "comparison-expected.json"]:
            shutil.copy2(ROOT / "tests" / "fixtures" / name, output / "verification" / name)
        for name in ["verify-installed.ps1", "verify-comparisons.ps1"]:
            shutil.copy2(ROOT / "scripts" / name, output / "verification" / name)
    files = {path.relative_to(output).as_posix(): digest(path)
             for path in sorted(output.rglob("*")) if path.is_file()}
    (output / "package-manifest.json").write_text(json.dumps({
        "platform": target,
        "build_evidence": build,
        "packaging_source_state": source_state(),
        "packaging_source_revision": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
        "packaging_source_modified": bool(subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT, text=True).strip()),
        "files": files,
    }, indent=2) + "\n", encoding="utf-8")
    print(output)


if __name__ == "__main__":
    main()
