"""Download and verify the pinned debugpy release for Python debugging.

Extracts the pure-Python wheel into target/tools/debugpy (git-ignored). The same
wheel serves every platform and Python version. No third-party Python packages
are required.
"""

from __future__ import annotations

import argparse
import hashlib
import shutil
import tempfile
import urllib.request
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

VERSION = "1.8.23"
WHEEL = f"debugpy-{VERSION}-py2.py3-none-any.whl"
SHA256 = "3de923cdca73124a59f380cef34fbfd7c04d1b9640128247551959f85a9c9813"
# PyPI files live under a hash of their content, so a new pin needs a new path:
# https://pypi.org/pypi/debugpy/1.8.23/json
URL = (
    "https://files.pythonhosted.org/packages/04/90/"
    f"727107de3bd0293183e511ef2dd89b2997b115593dfb8b0f58307f2ef11c/{WHEEL}"
)
# What the supervisor runs, relative to the installation.
ADAPTER = Path("debugpy", "adapter", "__main__.py")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def safe_extract_zip(archive: Path, destination: Path) -> None:
    root = destination.resolve()
    with zipfile.ZipFile(archive, "r") as zf:
        for info in zf.infolist():
            target = (destination / info.filename).resolve()
            if not target.is_relative_to(root):
                raise RuntimeError(f"Archive entry escapes destination: {info.filename}")
            zf.extract(info, destination)


def fetch(dest: Path, *, force: bool) -> None:
    version_file = dest / ".version"
    if (
        not force
        and (dest / ADAPTER).is_file()
        and version_file.is_file()
        and version_file.read_text(encoding="utf-8").strip() == VERSION
    ):
        print(f"debugpy {VERSION} is already installed at {dest}")
        return

    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="debugpy-", dir=dest.parent) as tmp:
        tmp_path = Path(tmp)
        archive_path = tmp_path / WHEEL
        print(f"Downloading {URL} ...")
        request = urllib.request.Request(
            URL,
            headers={"User-Agent": "CodingPad-dev-fetch-debugpy"},
        )
        with urllib.request.urlopen(request, timeout=120) as response, archive_path.open("wb") as out:
            shutil.copyfileobj(response, out)

        actual_sha256 = sha256_file(archive_path)
        if actual_sha256 != SHA256:
            raise RuntimeError(
                f"SHA-256 mismatch for {WHEEL}: expected {SHA256}, got {actual_sha256}"
            )
        print(f"Verified SHA-256: {actual_sha256}")

        # Keep the wheel's layout: debugpy adds the folder that holds its
        # package to sys.path while starting, so that folder must be its own.
        payload = tmp_path / "unpacked"
        payload.mkdir()
        safe_extract_zip(archive_path, payload)
        if not (payload / ADAPTER).is_file():
            raise RuntimeError(f"Expected {ADAPTER.as_posix()} inside {WHEEL}, not found")
        (payload / ".version").write_text(f"{VERSION}\n", encoding="utf-8")

        if dest.exists():
            shutil.rmtree(dest)
        shutil.move(str(payload), str(dest))

    print(f"Installed debugpy {VERSION} to {dest}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--dest",
        type=Path,
        default=ROOT / "target" / "tools" / "debugpy",
        help="Destination directory for the unpacked debugpy wheel",
    )
    parser.add_argument(
        "--force",
        action="store_true",
        help="Re-download and overwrite an existing installation",
    )
    args = parser.parse_args()
    fetch(args.dest, force=args.force)


if __name__ == "__main__":
    main()
