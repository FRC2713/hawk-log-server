"""Assemble a relocatable application directory from an already-built binary.

Build the binary first. No download or build occurs here.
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
    args = parser.parse_args()
    target = PLATFORMS.get((platform.system(), platform.machine()))
    if target is None:
        raise RuntimeError(f"Unsupported package host: {platform.system()} {platform.machine()}")
    binary = args.binary.resolve(strict=True)
    if binary.name != ("hawk-log-server.exe" if os.name == "nt" else "hawk-log-server"):
        raise ValueError("Provide the hawk-log-server executable for this platform")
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
    shutil.copy2(binary, output / binary.name)
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    guide = (ROOT / "README.md").read_text(encoding="utf-8")
    for directory in ("src", "tests", "evals"):
        guide = guide.replace(f"]({directory}/", f"](https://github.com/FRC2713/hawk-scope/blob/{revision}/{directory}/")
    (output / "README.md").write_text(guide, encoding="utf-8")
    for path in crt_files:
        shutil.copy2(path, output / path.name)
    notices = output / "licenses" / "hoot-polars"
    notices.mkdir(parents=True)
    for name in ["LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md"]:
        shutil.copy2(hoot_source / name, notices / name)
    shutil.copytree(ROOT / "deploy", output / "deploy")
    for script in (output / "deploy").glob("*.sh"):
        script.chmod(0o755)
    files = {path.relative_to(output).as_posix(): digest(path)
             for path in sorted(output.rglob("*")) if path.is_file()}
    (output / "package-manifest.json").write_text(json.dumps({
        "platform": target,
        "packaging_source_revision": revision,
        "files": files,
    }, indent=2) + "\n", encoding="utf-8")
    print(output)


if __name__ == "__main__":
    main()
