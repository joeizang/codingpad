"""The Tauri configuration that adds the debug adapters to an installer.

Each fetch script run with `--bundle-config` calls `set_resources` for its own
adapter, so the scripts can run in any order and keep each other's entries.
"""

from __future__ import annotations

import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BUNDLE_DIR = ROOT / "target" / "bundle-tools"
CONFIG = BUNDLE_DIR / "tauri.conf.json"


def set_resources(tool: str, resources: dict[Path, str], config: Path = CONFIG) -> None:
    """Replace what the installer puts in `tools/<tool>/`.

    `resources` maps each source to its path under that folder. A directory
    source is copied with everything in it, and "" puts it at the folder itself.
    Prefer a directory to many files: the Tauri CLI hands the whole configuration
    to Cargo in one environment variable, which Windows limits to 32,767
    characters and Linux to 128 KiB.
    """
    folder = f"tools/{tool}/"
    merged: dict[str, str] = {}
    if config.is_file():
        merged = json.loads(config.read_text(encoding="utf-8"))["bundle"]["resources"]
    merged = {source: target for source, target in merged.items() if not target.startswith(folder)}
    merged.update({str(source): folder + target for source, target in resources.items()})
    config.parent.mkdir(parents=True, exist_ok=True)
    config.write_text(json.dumps({"bundle": {"resources": merged}}, indent=2), encoding="utf-8")
