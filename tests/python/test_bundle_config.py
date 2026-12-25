"""Check what the installer resource configuration and staged CodeLLDB contain."""
import importlib.util
import itertools
import json
from pathlib import Path
import sys
import tempfile
import unittest

TOOLS = Path(__file__).resolve().parents[2] / "tools"


def load(name):
    # The scripts import bundle_config, which sits beside them.
    sys.path.insert(0, str(TOOLS))
    try:
        spec = importlib.util.spec_from_file_location(name.replace("-", "_"), TOOLS / f"{name}.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module
    finally:
        sys.path.remove(str(TOOLS))


class BundleConfigTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)

    def test_adapters_keep_each_others_resources_in_any_order(self):
        set_resources = load("bundle_config").set_resources
        dncdbg = {self.root / "dncdbg" / name: name for name in ("dncdbg", "libdbgshim.so")}
        codelldb = {self.root / "codelldb": ""}
        debugpy = {self.root / "debugpy" / "debugpy": "debugpy"}
        expected = {
            str(self.root / "dncdbg" / "dncdbg"): "tools/dncdbg/dncdbg",
            str(self.root / "dncdbg" / "libdbgshim.so"): "tools/dncdbg/libdbgshim.so",
            str(self.root / "codelldb"): "tools/codelldb/",
            str(self.root / "debugpy" / "debugpy"): "tools/debugpy/debugpy",
        }
        steps = [("dncdbg", dncdbg), ("codelldb", codelldb), ("debugpy", debugpy)]
        for order in itertools.permutations(steps):
            name = "-".join(tool for tool, _ in order)
            with self.subTest(name):
                config = self.root / name / "tauri.conf.json"

                def resources():
                    return json.loads(config.read_text(encoding="utf-8"))["bundle"]["resources"]

                set_resources(order[0][0], {self.root / "stale": "stale"}, config)
                for tool, entries in order:
                    set_resources(tool, entries, config)
                self.assertEqual(resources(), expected)
                # A platform without CodeLLDB still gets the other adapters.
                set_resources("codelldb", {}, config)
                self.assertEqual(
                    set(resources().values()),
                    {"tools/dncdbg/dncdbg", "tools/dncdbg/libdbgshim.so", "tools/debugpy/debugpy"},
                )

    def test_staged_codelldb_has_only_what_the_adapter_uses(self):
        prune = load("fetch-codelldb").prune
        for stdlib in ("lldb/lib/python3.12", "lldb/lib"):
            kept = {
                "adapter/codelldb",
                "adapter/scripts/codelldb/__init__.py",
                "lang_support/rust.py",
                "lldb/bin/lldb-server",
                "lldb/lib/lldb-python/lldb/__init__.py",
                f"{stdlib}/os.py",
            }
            dropped = {
                "extension.js",
                "bin/codelldb-launch",
                "lldb/lib/liblldb.lib",
                f"{stdlib}/site-packages/pip/__init__.py",
                f"{stdlib}/ensurepip/__init__.py",
            }
            with self.subTest(stdlib):
                payload = self.root / stdlib.replace("/", "-")
                for name in kept | dropped:
                    path = payload / name
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.touch()
                prune(payload)
                files = {path.relative_to(payload).as_posix() for path in payload.rglob("*") if path.is_file()}
                self.assertEqual(files, kept)


if __name__ == "__main__":
    unittest.main()
