"""claude_launch.py — record each `claude` a tm cell starts, and read facts F6 and F8 from that record (#13697).

Why: F6 (the config directory tm gives its `claude` child) and F8 (claude runs in a pid namespace other than the
  host's) were sampled from outside the run, which missed short launches. A cell's own record makes each fact
  measured for every tm cell, step 0 included, and a value from another cell can never stand in for it.
What: `install_shim` writes `<cell>/out/claude-shim/claude`, put first on the runner's PATH by `exec`. It appends one
  JSON line per start to `<cell>/out/claude-launch.jsonl` (cell id, print mode, `CLAUDE_CONFIG_DIR`, its own pid
  namespace or the reason it was not read; no argv, no other environment value) and then execs `<bin>/claude` with
  the same arguments, so claude keeps the shim's pid namespace. `cfgdir_fact` and `pidns_fact` read that file.
Test: `ClaudeLaunchTests` and `PidNsTests` in scripts/tool_study/tests/test_launcher.py.
"""

from __future__ import annotations

import json
import os
import sys
from pathlib import Path

import study_config as sc

SHIM_DIR = "out/claude-shim"
RECORD = "out/claude-launch.jsonl"
# #13697: F8. The shim reads its own namespace inside the wrap; the judge reads the host's outside it.
# Both are module attributes so tests can point them at a symlink (macOS has no /proc).
SHIM_PIDNS = "/proc/self/ns/pid"
HOST_PIDNS = "/proc/self/ns/pid"


class FactError(Exception):
    """A fact is not measured for this cell, or its value is wrong; never a pass."""


def install_shim(cell_dir: Path, launch: dict, env: dict[str, str]) -> None:
    """Write the recording `claude` for this cell and put its directory first on `env["PATH"]`."""
    real = Path(launch["argv"][0]).parent / "claude"  # `<bin>/tm`: claude sits in the same bin directory
    shim_dir = cell_dir / SHIM_DIR
    shim_dir.mkdir(parents=True, exist_ok=True)
    shim = shim_dir / "claude"
    shim.write_text(
        f"#!{sys.executable}\n"
        "import json, os, sys\n"
        # #13697: F8 — read before exec; exec keeps the namespace, so it is claude's. A failed read is recorded.
        "try:\n"
        f"    ns, why = os.readlink({SHIM_PIDNS!r}), None\n"
        "except OSError as e:\n"
        "    ns, why = None, f'{type(e).__name__}: errno {e.errno}'\n"
        f"rec = {{'cell': {launch['cell']!r}, 'print_mode': '-p' in sys.argv[1:],"
        " 'config_dir': os.environ.get('CLAUDE_CONFIG_DIR'), 'pidns': ns, 'pidns_error': why}\n"
        f"with open({str(cell_dir / RECORD)!r}, 'a', encoding='utf-8') as f:\n"
        "    f.write(json.dumps(rec) + '\\n')\n"
        f"os.execv({str(real)!r}, [{str(real)!r}, *sys.argv[1:]])\n",
        encoding="utf-8",
    )
    shim.chmod(0o755)
    env["PATH"] = f"{shim_dir}:{env['PATH']}"


def _records(cell_dir: Path, fact: str) -> tuple[str, list[dict]]:
    """Return (cell id, launch records) of this tm cell; raise FactError on no record or a line of another cell."""
    launch = json.loads((cell_dir / "out/launch.json").read_text(encoding="utf-8"))
    cell = launch["cell"]
    if launch["runner"] != "tm":
        raise FactError(f"{fact} {cell}: not a tm cell")
    path = cell_dir / RECORD
    if not path.is_file():
        raise FactError(f"{fact} {cell}: no claude launch recorded in {path}")
    recs = []
    for n, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        try:
            rec = json.loads(line)
        except json.JSONDecodeError as exc:
            raise FactError(f"{fact} {cell}: line {n} of {path} is not JSON") from exc
        if not isinstance(rec, dict) or rec.get("cell") != cell:
            raise FactError(f"{fact} {cell}: line {n} of {path} is not a launch of this cell")
        recs.append(rec)
    if not recs:
        raise FactError(f"{fact} {cell}: no claude launch recorded in {path}")
    return cell, recs


def cfgdir_fact(cell_dir: Path) -> tuple[str, int]:
    """Return (config dir, print-mode launches) read from this cell's own record; raise FactError otherwise.

    Why: a fail-open-sensitive fact: no record, a record of another cell, or a wrong value must fail (#13697).
    What: the cell must be a tm cell with `out/claude-launch.jsonl`; every line must name this cell; at least one
      line is a print-mode launch; every print-mode launch carries `<home tm resolves>/` + TM_CONFIG_UNDER_HOME.
    Test: `test_step0_f6_is_read_from_its_own_launch`, `test_step0_f6_fails_without_its_own_launch`.
    """
    cell, recs = _records(cell_dir, "F6")
    launch = json.loads((cell_dir / "out/launch.json").read_text(encoding="utf-8"))
    want = str(sc.tm_launch_home(launch["env"]) / sc.TM_CONFIG_UNDER_HOME)
    runs = 0
    for rec in recs:
        if rec.get("print_mode") is True:
            runs += 1
            if rec.get("config_dir") != want:
                raise FactError(f"F6 {cell}: CLAUDE_CONFIG_DIR={rec.get('config_dir')!r}, expected {want!r}")
    if runs == 0:
        raise FactError(f"F6 {cell}: no print-mode claude launch recorded in {cell_dir / RECORD}")
    return want, runs


def pidns_fact(cell_dir: Path) -> tuple[str, int, str]:
    """Return (claude pid namespaces, launches, host namespace) for this cell; raise FactError otherwise.

    Why: F8 must be measured for every launch, short ones included; any unread launch fails (#13697).
    What: reads the host namespace from HOST_PIDNS (run outside the wrap), then this cell's own records (same
      rules as F6); every record must carry a read namespace that differs from the host's.
    Test: `PidNsTests` in scripts/tool_study/tests/test_launcher.py.
    """
    cell, recs = _records(cell_dir, "F8")
    try:
        host = os.readlink(HOST_PIDNS)
    except OSError as exc:
        raise FactError(f"F8 {cell}: host pid namespace not read from {HOST_PIDNS}: {exc}") from exc
    seen = set()
    for n, rec in enumerate(recs, 1):
        ns = rec.get("pidns")
        if not isinstance(ns, str) or not ns:
            why = rec.get("pidns_error") or "no pidns in the record"
            raise FactError(f"F8 {cell}: launch {n} pid namespace not read ({why})")
        if ns == host:
            raise FactError(f"F8 {cell}: launch {n} ran in the host pid namespace {host}")
        seen.add(ns)
    return ",".join(sorted(seen)), len(recs), host
