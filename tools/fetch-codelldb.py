"""Download and verify a pinned CodeLLDB release for Rust debugging.

Extracts into target/tools/codelldb (git-ignored), so the adapter ends up at
target/tools/codelldb/adapter/codelldb beside the LLDB libraries it loads. No
third-party Python packages are required; works on Linux and Windows.
"""

from __future__ import annotations

import argparse
import hashlib
import platform
import shutil
import stat
import sys
import tempfile
import urllib.request
import zipfile
from pathlib import Path

from bundle_config import BUNDLE_DIR, set_resources

ROOT = Path(__file__).resolve().parent.parent

VERSION = "1.12.3"
BASE_URL = f"https://github.com/vadimcn/codelldb/releases/download/v{VERSION}"

# macOS is shelved (D85), and CodeLLDB publishes no Windows arm64 build.
ASSETS: dict[tuple[str, str], tuple[str, str]] = {
    ("linux", "x86_64"): (
        "codelldb-linux-x64.vsix",
        "1cd7f386598022b51a5b93b9ffa23e812b23f519cfe1833384ec4bef4bfd1be1",
    ),
    ("linux", "arm64"): (
        "codelldb-linux-arm64.vsix",
        "0887f67d440554617894266f80706b700907c36b95e6e49d23b95a0e05318101",
    ),
    ("windows", "x86_64"): (
        "codelldb-win32-x64.vsix",
        "a916e509308dac817732f63ca604a8b93ed29cd16f38a2fa9f0b64ed58e8f51a",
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
    return "codelldb.exe" if os_name == "windows" else "codelldb"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def safe_extract_zip(archive: Path, destination: Path) -> None:
    """Extract regular files and directories, keeping the owner's execute bit."""
    root = destination.resolve()
    with zipfile.ZipFile(archive, "r") as zf:
        for info in zf.infolist():
            target = (destination / info.filename).resolve()
            if not target.is_relative_to(root):
                raise RuntimeError(f"Archive entry escapes destination: {info.filename}")
            mode = info.external_attr >> 16
            if stat.S_IFMT(mode) not in (0, stat.S_IFREG, stat.S_IFDIR):
                raise RuntimeError(f"Unexpected zip entry type: {info.filename}")
            extracted = Path(zf.extract(info, destination))
            if extracted.is_file():
                # zipfile drops Unix permissions. Never stage a file that other
                # users can write to, whatever the archive recorded.
                extracted.chmod(0o755 if mode & stat.S_IXUSR else 0o644)


def required_files(os_name: str) -> list[str]:
    """The programs and the libraries that they and LLDB's Python load."""
    if os_name == "windows":
        return [
            "adapter/codelldb.exe",
            "adapter/msdia140.dll",
            "lldb/bin/liblldb.dll",
            "lldb/bin/lldb-server.exe",
            "lldb/bin/msvcp140.dll",
            "lldb/bin/python3.dll",
            "lldb/bin/python312.dll",
            "lldb/bin/vcruntime140.dll",
            "lldb/bin/vcruntime140_1.dll",
            "lldb/DLLs/libcrypto-3-x64.dll",
            "lldb/DLLs/libffi-8.dll",
            "lldb/DLLs/libssl-3-x64.dll",
        ]
    return [
        "adapter/codelldb",
        "lldb/bin/lldb-server",
        "lldb/lib/liblldb.so",
        "lldb/lib/libpython312.so",
    ]


def set_executable(payload: Path) -> None:
    """Mark the adapter, LLDB's programs and its shared libraries executable,
    even if an archive was packed without Unix permissions."""
    for path in [
        payload / "adapter" / "codelldb",
        *(payload / "lldb" / "bin").iterdir(),
        *(payload / "lldb" / "lib").glob("*.so*"),
    ]:
        if path.is_file():
            path.chmod(0o755)


def prune(payload: Path) -> None:
    """Leave only what the adapter uses at run time, for the installer.

    The rest is the VS Code extension, a launcher for it (25 MB), LLDB's import
    library for C++ programs, and pip, which bundles some twenty packages.
    """
    for path in payload.iterdir():
        if path.name in ("adapter", "lang_support", "lldb"):
            continue
        if path.is_dir():
            shutil.rmtree(path)
        else:
            path.unlink()
    (payload / "lldb" / "lib" / "liblldb.lib").unlink(missing_ok=True)
    # The standard library is in lib/python3.12 on Linux and in lib on Windows.
    for package in ("site-packages/pip", "ensurepip"):
        for path in [
            payload / "lldb" / "lib" / package,
            *(payload / "lldb" / "lib").glob(f"python3*/{package}"),
        ]:
            if path.is_dir():
                shutil.rmtree(path)


def prepare_bundle_config(os_name: str, arch: str) -> None:
    dest = BUNDLE_DIR / "codelldb"
    if (os_name, arch) not in ASSETS:
        # C# debugging still works there, so build the installer without it.
        print(f"Skipping CodeLLDB, which has no {VERSION} build for {os_name} {arch}")
        set_resources("codelldb", {})
        return
    fetch(os_name, arch, dest, force=True)
    prune(dest)
    set_resources("codelldb", {dest: ""})


def fetch(os_name: str, arch: str, dest: Path, *, force: bool) -> None:
    if (os_name, arch) not in ASSETS:
        raise RuntimeError(f"CodeLLDB {VERSION} has no build for {os_name} {arch}")
    asset_name, expected_sha256 = ASSETS[(os_name, arch)]
    exe_path = dest / "adapter" / executable_name(os_name)
    version_file = dest / ".version"

    if (
        not force
        and all((dest / name).is_file() for name in required_files(os_name))
        and version_file.is_file()
        and version_file.read_text(encoding="utf-8").strip() == VERSION
    ):
        print(f"CodeLLDB {VERSION} is already installed at {exe_path}")
        return

    url = f"{BASE_URL}/{asset_name}"
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="codelldb-", dir=dest.parent) as tmp:
        tmp_path = Path(tmp)
        archive_path = tmp_path / asset_name
        print(f"Downloading {url} ...")
        request = urllib.request.Request(url, headers={"User-Agent": "fetch-codelldb"})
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
        safe_extract_zip(archive_path, unpacked)

        payload = unpacked / "extension"
        for name in required_files(os_name):
            if not (payload / name).is_file():
                raise RuntimeError(f"Expected {name} inside {asset_name}, not found")
        if os_name != "windows":
            set_executable(payload)

        (payload / ".version").write_text(f"{VERSION}\n", encoding="utf-8")

        if dest.exists():
            shutil.rmtree(dest)
        shutil.move(str(payload), str(dest))

    print(f"Installed CodeLLDB {VERSION} to {exe_path}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    destination = parser.add_mutually_exclusive_group()
    destination.add_argument(
        "--dest",
        type=Path,
        default=ROOT / "target" / "tools" / "codelldb",
        help="Destination directory for unpacked CodeLLDB files",
    )
    destination.add_argument(
        "--bundle-config",
        action="store_true",
        help="Fetch a fresh verified adapter and add it to the installer resource configuration",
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
