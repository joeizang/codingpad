"""Download and verify a pinned dncdbg release for local C# debugging.

Extracts into target/tools/dncdbg (git-ignored). No third-party Python
packages are required; works on Linux, Windows, and macOS.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import platform
import shutil
import stat
import sys
import tarfile
import tempfile
import urllib.request
import zipfile
from pathlib import Path

VERSION = "1.4.0"
BASE_URL = f"https://github.com/viewizard/dncdbg/releases/download/v{VERSION}"

ASSETS: dict[tuple[str, str], tuple[str, str]] = {
    ("linux", "x86_64"): (
        "dncdbg-1.4.0-linux-x64.tar.gz",
        "c84b73256ad308e8ef19237dc2bbc348f63adef13310fe9fc1a4d7e477afb9e7",
    ),
    ("linux", "arm64"): (
        "dncdbg-1.4.0-linux-arm64.tar.gz",
        "d849a2d01126780c700d3e50d9c0b92f1fbefaf0b9ba390a299e557e6a451ce0",
    ),
    ("windows", "x86_64"): (
        "dncdbg-1.4.0-windows-x64.zip",
        "be68d80cc3ebfc792cdebabb994f4ddaf01acc6f7ad82ad5a30fc90426e0a87a",
    ),
    ("windows", "arm64"): (
        "dncdbg-1.4.0-windows-arm64.zip",
        "4bceeb1d7469687ee56771116de0fbc4727487a9a9d7a9dd46a857b080d5650a",
    ),
    ("darwin", "arm64"): (
        "dncdbg-1.4.0-macos-arm64.zip",
        "e7c137862f2cbffd2c2c5e0a7e16b5189b13cb06b9061ce578c58bd223ff7fb9",
    ),
    ("darwin", "x86_64"): (
        "dncdbg-1.4.0-macos-x64.zip",
        "f2a9e350e039bb317a5969808ab960df5e8292d2a08a155946fa1cd5c7ede427",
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


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--dest",
        type=Path,
        default=Path(__file__).resolve().parent.parent / "target" / "tools" / "dncdbg",
        help="Destination directory for unpacked dncdbg files",
    )
    parser.add_argument(
        "--force",
        action="store_true",
        help="Re-download and overwrite an existing installation",
    )
    args = parser.parse_args()

    os_name, arch = detect_platform()
    asset_name, expected_sha256 = ASSETS[(os_name, arch)]
    exe_name = executable_name(os_name)
    dest: Path = args.dest
    exe_path = dest / exe_name
    version_file = dest / ".version"

    if (
        not args.force
        and exe_path.is_file()
        and version_file.is_file()
        and version_file.read_text(encoding="utf-8").strip() == VERSION
    ):
        print(f"dncdbg {VERSION} is already installed at {exe_path}")
        return 0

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
            mode = staged_exe.stat().st_mode
            staged_exe.chmod(mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

        (payload / ".version").write_text(f"{VERSION}\n", encoding="utf-8")

        if dest.exists():
            shutil.rmtree(dest)
        shutil.move(str(payload), str(dest))

    print(f"Installed dncdbg {VERSION} to {exe_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
