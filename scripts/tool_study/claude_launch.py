"""claude_launch.py — record each `claude` a tm cell starts, and read fact F6 from that record (#13697).

Why: F6 (the config directory tm gives its `claude` child) was sampled from outside the run, which missed the
  short step 0 launch. A cell's own record makes the fact measured for every tm cell, step 0 included, and a value
  from another cell can never stand in for it.
What: `install_shim` writes `<cell>/out/claude-shim/claude`, put first on the runner's PATH by `exec`. It appends one
  JSON line per start to `<cell>/out/claude-launch.jsonl` (cell id, print mode, `CLAUDE_CONFIG_DIR`; no argv, no
  other environment value) and then execs `<bin>/claude` with the same arguments. `cfgdir_fact` reads that file.
Test: `ClaudeLaunchTests` in scripts/tool_study/tests/test_launcher.py.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

import study_config as sc

SHIM_DIR = "out/claude-shim"
RECORD = "out/claude-launch.jsonl"


class FactError(Exception):
    """F6 is not measured for this cell, or its value is wrong; never a pass."""


def install_shim(cell_dir: Path, launch: dict, env: dict[str, str]) -> None:
    """Write the recording `claude` for this cell and put its directory first on `env["PATH"]`."""
    real = Path(launch["argv"][0]).parent / "claude"  # `<bin>/tm`: claude sits in the same bin directory
    shim_dir = cell_dir / SHIM_DIR
    shim_dir.mkdir(parents=True, exist_ok=True)
    shim = shim_dir / "claude"
    shim.write_text(
        f"#!{sys.executable}\n"
        "import json, os, sys\n"
        f"rec = {{'cell': {launch['cell']!r}, 'print_mode': '-p' in sys.argv[1:],"
        " 'config_dir': os.environ.get('CLAUDE_CONFIG_DIR')}\n"
        f"with open({str(cell_dir / RECORD)!r}, 'a', encoding='utf-8') as f:\n"
        "    f.write(json.dumps(rec) + '\\n')\n"
        f"os.execv({str(real)!r}, [{str(real)!r}, *sys.argv[1:]])\n",
        encoding="utf-8",
    )
    shim.chmod(0o755)
    env["PATH"] = f"{shim_dir}:{env['PATH']}"


def cfgdir_fact(cell_dir: Path) -> tuple[str, int]:
    """Return (config dir, print-mode launches) read from this cell's own record; raise FactError otherwise.

    Why: a fail-open-sensitive fact: no record, a record of another cell, or a wrong value must fail (#13697).
    What: the cell must be a tm cell with `out/claude-launch.jsonl`; every line must name this cell; at least one
      line is a print-mode launch; every print-mode launch carries `<home tm resolves>/` + TM_CONFIG_UNDER_HOME.
    Test: `test_step0_f6_is_read_from_its_own_launch`, `test_step0_f6_fails_without_its_own_launch`.
    """
    launch = json.loads((cell_dir / "out/launch.json").read_text(encoding="utf-8"))
    cell = launch["cell"]
    if launch["runner"] != "tm":
        raise FactError(f"F6 {cell}: not a tm cell")
    path = cell_dir / RECORD
    if not path.is_file():
        raise FactError(f"F6 {cell}: no claude launch recorded in {path}")
    want = str(sc.tm_launch_home(launch["env"]) / sc.TM_CONFIG_UNDER_HOME)
    runs = 0
    for n, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        try:
            rec = json.loads(line)
        except json.JSONDecodeError as exc:
            raise FactError(f"F6 {cell}: line {n} of {path} is not JSON") from exc
        if not isinstance(rec, dict) or rec.get("cell") != cell:
            raise FactError(f"F6 {cell}: line {n} of {path} is not a launch of this cell")
        if rec.get("print_mode") is True:
            runs += 1
            if rec.get("config_dir") != want:
                raise FactError(f"F6 {cell}: CLAUDE_CONFIG_DIR={rec.get('config_dir')!r}, expected {want!r}")
    if runs == 0:
        raise FactError(f"F6 {cell}: no print-mode claude launch recorded in {path}")
    return want, runs
