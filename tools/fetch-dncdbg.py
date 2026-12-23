"""Download and verify a pinned dncdbg release for C# debugging.

Extracts into target/tools/dncdbg (git-ignored). No third-party Python
packages are required; works on Linux, Windows, and macOS.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TAURI_DIR = ROOT / "apps" / "desktop" / "src-tauri"
BUNDLE_DIR = ROOT / "target" / "bundle-tools"

VERSION = "1.4.1"
BASE_URL = f"https://github.com/viewizard/dncdbg/releases/download/v{VERSION}"

ASSETS: dict[tuple[str, str], tuple[str, str]] = {
    ("linux", "x86_64"): (
        "dncdbg-1.4.1-linux-x64.tar.gz",
        "a62370497cbf5956f78f7ee43056fd62b3b020d1b9ad21c422c4a3f51bc64b9d",
    ),
    ("linux", "arm64"): (
        "dncdbg-1.4.1-linux-arm64.tar.gz",
        "205d10e351c63315dfb68200335660e0d8c11aef9e7b21a30eb06a61c9684ebf",
    ),
    ("windows", "x86_64"): (
        "dncdbg-1.4.1-windows-x64.zip",
        "69cfaa2bcef3e2299ead0e672cd50c4c52cceadb7fcbbf84e47412993a3bd856",
    ),
    ("windows", "arm64"): (
        "dncdbg-1.4.1-windows-arm64.zip",
        "e5553723ec8868fe017dde979191e9a7cda2489eb3f89934858728ce86529c57",
    ),
    ("darwin", "arm64"): (
        "dncdbg-1.4.1-macos-arm64.zip",
        "bf752b9720e5edc8123ce8ad8bbc3c1f7aa514874fb356d739cfeb4c0edb003e",
    ),
    ("darwin", "x86_64"): (
        "dncdbg-1.4.1-macos-x64.zip",
        "7696d015d0152db19e803bda9fda70329d979fb2073d89cb17ead2b464f99d81",
    ),
}


def detect_platform() -> tuple[str, str]:
    system = sys.platform
    if system.startswith("linux"):
        os_name = "linux"
    elif system in ("win32", "cygwin"):
        os_name = "windows"
    elif system == "darwin":
        os_name = "darwin"
    else:
        raise RuntimeError(f"Unsupported operating system: {system}")

    machine = platform.machine().lower()
    if machine in ("x86_64", "amd64"):
        arch = "x86_64"
    elif machine in ("aarch64", "arm64"):
        arch = "arm64"
    else:
        raise RuntimeError(f"Unsupported architecture: {machine}")

    return (os_name, arch)


def executable_name(os_name: str) -> str:
    return "dncdbg.exe" if os_name == "windows" else "dncdbg"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def safe_extract_tar(archive: Path, destination: Path) -> None:
    root = destination.resolve()
    with tarfile.open(archive, "r:gz") as tar:
        for member in tar.getmembers():
            target = (destination / member.name).resolve()
            if not target.is_relative_to(root):
                raise RuntimeError(f"Archive entry escapes destination: {member.name}")
            if not (member.isfile() or member.isdir()):
                raise RuntimeError(f"Unexpected tar entry type: {member.name}")
            if not Path(member.name).name.startswith("._"):
                tar.extract(member, destination)


def safe_extract_zip(archive: Path, destination: Path) -> None:
    root = destination.resolve()
    with zipfile.ZipFile(archive, "r") as zf:
        for info in zf.infolist():
            target = (destination / info.filename).resolve()
            if not target.is_relative_to(root):
                raise RuntimeError(f"Archive entry escapes destination: {info.filename}")
            parts = Path(info.filename).parts
            if "__MACOSX" not in parts and not any(part.startswith("._") for part in parts):
                zf.extract(info, destination)


def prepare_bundle_config(os_name: str, arch: str) -> None:
    resources = {}
    if (os_name, arch) == ("darwin", "x86_64"):
        print("Skipping dncdbg for Intel macOS (D83)")
    else:
        dest = BUNDLE_DIR / "dncdbg"
        fetch(os_name, arch, dest, force=True)
        exe_name = executable_name(os_name)
        shim_name = {
            "linux": "libdbgshim.so",
            "windows": "dbgshim.dll",
            "darwin": "libdbgshim.dylib",
        }[os_name]
        shim = dest / shim_name
        if not shim.is_file():
            raise RuntimeError(f"Missing {shim_name} in the verified dncdbg archive")

        if os_name == "darwin":
            # Tauri copies resources before signing the app, but only signs
            # frameworks and sidecars individually. Sign both Mach-O files first.
            config = json.loads((TAURI_DIR / "tauri.macos.conf.json").read_text(encoding="utf-8"))
            identity = os.environ.get(
                "APPLE_SIGNING_IDENTITY", config["bundle"]["macOS"]["signingIdentity"]
            )
            signing_args = ["--timestamp", "--options", "runtime"] if identity != "-" else []
            for name in (shim_name, exe_name):
                subprocess.run(
                    ["codesign", "--force", "--sign", identity, *signing_args, str(dest / name)],
                    check=True,
                )

        resources = {str(dest / name): f"tools/dncdbg/{name}" for name in (exe_name, shim_name)}

    BUNDLE_DIR.mkdir(parents=True, exist_ok=True)
    (BUNDLE_DIR / "tauri.conf.json").write_text(
        json.dumps({"bundle": {"resources": resources}}), encoding="utf-8"
    )


def fetch(os_name: str, arch: str, dest: Path, *, force: bool) -> None:
    asset_name, expected_sha256 = ASSETS[(os_name, arch)]
    exe_name = executable_name(os_name)
    exe_path = dest / exe_name
    version_file = dest / ".version"

    if (
        not force
        and exe_path.is_file()
        and version_file.is_file()
        and version_file.read_text(encoding="utf-8").strip() == VERSION
    ):
        print(f"dncdbg {VERSION} is already installed at {exe_path}")
        return

    url = f"{BASE_URL}/{asset_name}"
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="dncdbg-", dir=dest.parent) as tmp:
        tmp_path = Path(tmp)
        archive_path = tmp_path / asset_name
        print(f"Downloading {url} ...")
        request = urllib.request.Request(
            url,
            headers={"User-Agent": "CodingPad-dev-fetch-dncdbg"},
        )
        with urllib.request.urlopen(request, timeout=120) as response, archive_path.open("wb") as out:
            shutil.copyfileobj(response, out)

        actual_sha256 = sha256_file(archive_path)
        if actual_sha256 != expected_sha256:
            raise RuntimeError(
                f"SHA-256 mismatch for {asset_name}: expected {expected_sha256}, got {actual_sha256}"
            )
        print(f"Verified SHA-256: {actual_sha256}")

        unpacked = tmp_path / "unpacked"
        unpacked.mkdir()
        if asset_name.endswith(".tar.gz"):
            safe_extract_tar(archive_path, unpacked)
        elif asset_name.endswith(".zip"):
            safe_extract_zip(archive_path, unpacked)
        else:
            raise RuntimeError(f"Unsupported archive format: {asset_name}")

        payload = unpacked / "dncdbg"
        staged_exe = payload / exe_name
        if not staged_exe.is_file():
            raise RuntimeError(f"Expected {exe_name} inside {asset_name}, not found")

        if os_name != "windows":
            # Upstream archives can record files as writable by everyone (the
            # Linux tar has libdbgshim.so at 0777). Stage nothing that way.
            shim_name = {"linux": "libdbgshim.so", "darwin": "libdbgshim.dylib"}[os_name]
            for path in payload.rglob("*"):
                if path.is_file():
                    executable = path.name in (exe_name, shim_name)
                    path.chmod(0o755 if executable else path.stat().st_mode & 0o644)

        (payload / ".version").write_text(f"{VERSION}\n", encoding="utf-8")

        if dest.exists():
            shutil.rmtree(dest)
        shutil.move(str(payload), str(dest))

    print(f"Installed dncdbg {VERSION} to {exe_path}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    destination = parser.add_mutually_exclusive_group()
    destination.add_argument(
        "--dest",
        type=Path,
        default=ROOT / "target" / "tools" / "dncdbg",
        help="Destination directory for unpacked dncdbg files",
    )
    destination.add_argument(
        "--bundle-config",
        action="store_true",
        help="Fetch a fresh verified adapter and generate the installer resource configuration",
    )
    parser.add_argument(
        "--force",
        action="store_true",
        help="Re-download and overwrite an existing installation",
    )
    args = parser.parse_args()

    os_name, arch = detect_platform()
    if args.bundle_config:
        prepare_bundle_config(os_name, arch)
    else:
        fetch(os_name, arch, args.dest, force=args.force)


if __name__ == "__main__":
    main()
