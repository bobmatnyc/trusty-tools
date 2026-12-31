"""The installer stages every module the phone gateway imports (#14306).

What: loads install-mobile-gateway.py as a module, which only defines its
constants and functions; ``main`` performs a real install and is never called.
Run: ``python3 -B -m unittest -v test_install_modules`` from this directory.
"""

import ast
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
PROBE = """
import json, sys
import mobile_gateway
print(json.dumps({name: module.__file__ for name, module in sys.modules.items() if name in sys.argv[1:]}))
"""


def installer():
    spec = importlib.util.spec_from_file_location("install_mobile_gateway", HERE / "install-mobile-gateway.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def staged():
    return installer().MODULES


class StagedModules(unittest.TestCase):
    def test_the_staged_list_alone_imports_the_gateway(self):
        modules = staged()
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp).resolve()
            for name in modules:
                shutil.copyfile(HERE / name, folder / name)
            # -c puts the working folder first on sys.path; installed packages follow, this folder does not.
            packages = os.pathsep.join(p for p in sys.path if p and Path(p).resolve() != HERE)
            result = subprocess.run([sys.executable, "-B", "-c", PROBE, *(Path(name).stem for name in modules)],
                                    cwd=folder, env={**os.environ, "HOME": temp, "PYTHONPATH": packages},
                                    capture_output=True, text=True, timeout=60)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout), {Path(name).stem: str(folder / name) for name in modules})

    def test_every_local_import_is_staged_even_inside_a_function(self):
        modules = staged()
        for name in modules:
            for node in ast.walk(ast.parse((HERE / name).read_text())):
                found = ([alias.name for alias in node.names] if isinstance(node, ast.Import)
                         else [node.module] if isinstance(node, ast.ImportFrom) and node.module else [])
                for module in found:
                    if (HERE / f"{module}.py").is_file():
                        self.assertIn(f"{module}.py", modules, f"{name} imports {module}")

    def test_the_speech_worker_starts_from_the_files_of_each_install(self):
        """#14217: -I leaves the script's folder off sys.path; the Mac app copies fewer files."""
        listed = re.search(r"cp NativeSession/\{([\w,]+)\}\.py", (HERE / "build-app.sh").read_text())[1]
        for modules in (staged(), [name + ".py" for name in listed.split(",")]):
            with self.subTest(modules=modules), tempfile.TemporaryDirectory() as temp:
                for name in modules:
                    shutil.copyfile(HERE / name, Path(temp) / name)
                result = subprocess.run([sys.executable, "-I", str(Path(temp) / "marin_speech.py")],
                                        capture_output=True, text=True, timeout=60)
                # Every import worked: it stops only at the missing socket number.
                self.assertIn("IndexError", result.stderr)
                # A cache folder inside the signed Mac app breaks its signature.
                self.assertFalse((Path(temp) / "__pycache__").exists())


class OwnerLimit(unittest.TestCase):
    def test_the_install_sets_the_owner_limit_only_where_none_is_named(self):
        """#14837: 20 USD a day, written into the gateway's settings; a value already there stays."""
        module = installer()
        with tempfile.TemporaryDirectory() as temp:
            state = Path(temp)
            path = state / module.MARIN_SETTINGS
            module.set_marin_limit(state)
            self.assertEqual(json.loads(path.read_text()), {"spend_limit_usd": 20})
            path.write_text(json.dumps({"price_per_minute_usd": 0.03, "spend_limit_usd": None}))
            module.set_marin_limit(state)
            self.assertEqual(json.loads(path.read_text()), {"price_per_minute_usd": 0.03, "spend_limit_usd": None})
            path.write_text(json.dumps({"price_per_minute_usd": 0.03}))
            module.set_marin_limit(state)
            self.assertEqual(json.loads(path.read_text()), {"price_per_minute_usd": 0.03, "spend_limit_usd": 20})


if __name__ == "__main__":
    unittest.main()
