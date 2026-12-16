"""Download and verify a pinned netcoredbg release for local C# debugging.

Extracts into target/tools/netcoredbg (git-ignored). No third-party Python
packages are required; works on Linux, Windows, and Apple-silicon macOS.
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

VERSION = "3.2.0-1092"
BASE_URL = f"https://github.com/Samsung/netcoredbg/releases/download/{VERSION}"

ASSETS: dict[tuple[str, str], tuple[str, str]] = {
    ("linux", "x86_64"): (
        "netcoredbg-linux-amd64.tar.gz",
        "080eb3b2d2152465f599d3b33d1ee6e747794e11cc0a3773ec689f5e5f2c5afa",
    ),
    ("linux", "arm64"): (
        "netcoredbg-linux-arm64.tar.gz",
        "065ff49badec8a695dbea2de6ab6a330c774a191e426a217ab8cc05250627ccb",
    ),
    ("windows", "x86_64"): (
        "netcoredbg-win64.zip",
        "3c410a45fa502415203a94fcb88654af65bf8e3dac158a5527a722e7a6b9274a",
    ),
    ("darwin", "arm64"): (
        "netcoredbg-osx-arm64.zip",
        "f4fa33b3ff874910cc184b4bb3b9c56d0abdf5c6521cee0b144d7c6e4a6e59ea",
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
    return "netcoredbg.exe" if os_name == "windows" else "netcoredbg"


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
        tar.extractall(destination)


def safe_extract_zip(archive: Path, destination: Path) -> None:
    root = destination.resolve()
    with zipfile.ZipFile(archive, "r") as zf:
        for info in zf.infolist():
            target = (destination / info.filename).resolve()
            if not target.is_relative_to(root):
                raise RuntimeError(f"Archive entry escapes destination: {info.filename}")
        zf.extractall(destination)


def unwrap_single_dir(directory: Path) -> Path:
    entries = [entry for entry in directory.iterdir() if entry.name != "__MACOSX"]
    if len(entries) == 1 and entries[0].is_dir():
        return entries[0]
    return directory


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--dest",
        type=Path,
        default=Path(__file__).resolve().parent.parent / "target" / "tools" / "netcoredbg",
        help="Destination directory for unpacked netcoredbg files",
    )
    parser.add_argument(
        "--force",
        action="store_true",
        help="Re-download and overwrite an existing installation",
    )
    args = parser.parse_args()

    os_name, arch = detect_platform()
    key = (os_name, arch)
    if key not in ASSETS:
        if key == ("darwin", "x86_64"):
            print(
                f"netcoredbg {VERSION} has no Intel macOS build (see D83).",
                file=sys.stderr,
            )
        else:
            print(
                f"No pinned netcoredbg {VERSION} asset for {os_name}/{arch}.",
                file=sys.stderr,
            )
        return 1

    asset_name, expected_sha256 = ASSETS[key]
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
        print(f"netcoredbg {VERSION} is already installed at {exe_path}")
        return 0

    url = f"{BASE_URL}/{asset_name}"
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="netcoredbg-", dir=dest.parent) as tmp:
        tmp_path = Path(tmp)
        archive_path = tmp_path / asset_name
        print(f"Downloading {url} ...")
        request = urllib.request.Request(
            url,
            headers={"User-Agent": "CodingPad-dev-fetch-netcoredbg"},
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

        payload = unwrap_single_dir(unpacked)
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

    print(f"Installed netcoredbg {VERSION} to {exe_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
