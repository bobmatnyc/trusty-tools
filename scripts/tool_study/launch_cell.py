#!/usr/bin/env python3
"""launch_cell.py — write one study cell's configuration and launch it (#13697).

Why: 24 cells (3 runners x 2 arms x 4 workflows) must run from configuration
  that lives only under the row's run root, and the two arms of a cell must
  differ only in tool loading. This is the one place that writes that set.
What:
  `cell`    validates the runner, arm and workflow, writes `<run-root>/<cell id>/`
            (cfg/ home/ proj/ out/ capture/ metrics/), commits proj/ with a fixed
            date so every cell has the same base commit, writes out/launch.json and
            prints the launch command. A gap cell is written and marked, not launched.
  `step0`   the same for step 0 of the run plan, rooted at the run root itself.
  `fixture` copies the three fixture files into `<sandbox>/fixture/`.
  `exec`    runs a written cell: counts `sk-or-` occurrences under the cell (`tm`: and the
            home tm resolves) before and after, prints each entry the scan did not read,
            records the clock in out/run.json and exits with the runner's status.
            Environment values passed by name are read at exec time and never
            written to a file. A tm cell's two config files are first copied to
            the home tm resolves for that environment (`stage_tm_config`).
  `final-scan` repeats the count on a run cell once the daemons have stopped; it writes nothing.
  `cfgdir`  reads fact F6 from the tm cell's own claude launch record (`claude_launch.py`); exit 5 when not measured.
  `pidns`   reads fact F8 the same way, run outside the wrap: every launch in a pid namespace other than the host's.
  Every failure exits non-zero with a message on stderr; a bad argument writes nothing.
Test: scripts/tool_study/tests/test_launcher.py (`LauncherTests`, `ExecTests`, `StageTests`, `KeyScanTests`).
"""

from __future__ import annotations

import argparse
import errno
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import claude_launch as cl  # noqa: E402
import study_config as sc  # noqa: E402

FIXTURE = HERE / "fixture"
KEY_PREFIX = b"sk-or-"
SCAN_CHUNK = 1 << 20
# #13697: the only entries the key scan skips; none of them holds file content, and opening one fails or blocks.
SKIP_KINDS = {stat.S_IFSOCK: "socket", stat.S_IFIFO: "fifo", stat.S_IFCHR: "char device", stat.S_IFBLK: "block device"}
SUBDIRS = ("cfg", "home", "proj", "out", "capture", "metrics")
STEP0_TASK = "Reply with only the word OK."
GIT_DATE = "2026-12-17T00:00:00Z"


def fail(msg: str, code: int = 2) -> int:
    print(f"launch_cell: {_redact(msg)}", file=sys.stderr)
    return code


def _redact(text: str) -> str:
    """Mask a key-like path component: a file name can hold a key, and no match is ever printed."""
    return re.sub(re.escape(KEY_PREFIX.decode()) + r"[^/]*", "<key prefix>", text)


def _abs(value: str, what: str) -> Path:
    p = Path(value)
    if not p.is_absolute():
        raise sc.SpecError(f"{what} must be an absolute path: {value!r}")
    return p


def _under(path: Path, root: Path) -> bool:
    try:
        path.resolve().relative_to(root.resolve())
        return True
    except ValueError:
        return False


def make_spec(args: argparse.Namespace, cell_id: str, runner: str, arm: str, workflow: str) -> sc.Spec:
    """Validate every path argument; raise SpecError before anything is written."""
    run_root = _abs(args.run_root, "--run-root")
    sandbox = _abs(args.sandbox, "--sandbox") if args.sandbox else run_root / "sb"
    if not _under(sandbox, run_root):  # #13697: every data path stays under the run root
        raise sc.SpecError(f"--sandbox must lie under the run root: {sandbox}")
    sock = f"{sandbox}/data/trusty-mpm/trusty-mpm.sock"
    if len(sock.encode()) > sc.SOCKET_MAX:
        raise sc.SpecError(
            f"sandbox socket path is {len(sock.encode())} bytes, over {sc.SOCKET_MAX}; use a shorter root"
        )
    repo = _abs(args.repo, "--repo")
    if not (repo / "scripts/tool_proxy/tool_proxy.py").is_file():
        raise sc.SpecError(f"--repo has no scripts/tool_proxy/tool_proxy.py: {repo}")
    for name in [*args.pass_env, *([args.capture_env] if args.capture_env else [])]:
        if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name):
            raise sc.SpecError(f"not an environment variable name: {name!r}")
    if runner == "tc" and not args.tc_agent:
        raise sc.SpecError("Trusty Code cells need --tc-agent")
    cell_dir = run_root if cell_id == "s0" else run_root / cell_id
    if cell_dir.exists() and cell_id != "s0" and any(cell_dir.iterdir()):
        raise sc.SpecError(f"cell directory is not empty: {cell_dir}")
    if cell_id == "s0" and any((run_root / d).exists() for d in SUBDIRS):
        raise sc.SpecError(f"step 0 root already holds a cell layout: {run_root}")
    return sc.Spec(
        runner=runner,
        arm=arm,
        workflow=workflow,
        cell_id=cell_id,
        cell_dir=cell_dir,
        run_root=run_root,
        sandbox=sandbox,
        repo=repo,
        bin_dir=_abs(args.bin_dir, "--bin-dir"),
        python=_abs(args.python, "--python"),
        model=args.model,
        tc_agent=args.tc_agent,
        capture_env=args.capture_env,
        pass_env=tuple(args.pass_env),
        task=STEP0_TASK if cell_id == "s0" else None,
        tm_timeout=300 if cell_id == "s0" else 600,
    )


def _git_proj(proj: Path, home: Path) -> str:
    """Commit proj/ with fixed identity and date, no user or system git config; return the commit sha."""
    env = {
        "PATH": "/usr/bin:/bin",
        "HOME": str(home),
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": str(home / ".gitconfig-study"),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "GIT_AUTHOR_NAME": "study",
        "GIT_AUTHOR_EMAIL": "study@example.com",
        "GIT_COMMITTER_NAME": "study",
        "GIT_COMMITTER_EMAIL": "study@example.com",
        "GIT_AUTHOR_DATE": GIT_DATE,
        "GIT_COMMITTER_DATE": GIT_DATE,
    }
    for cmd in (["init", "-q", "-b", "main"], ["add", "README.md"], ["commit", "-q", "-m", "study base"]):
        subprocess.run(["git", "-C", str(proj), *cmd], env=env, check=True, capture_output=True)
    out = subprocess.run(["git", "-C", str(proj), "rev-parse", "HEAD"], env=env, check=True, capture_output=True)
    return out.stdout.decode().strip()


def write_cell(s: sc.Spec) -> tuple[Path, str | None]:
    """Write the plan to disk; return (launch.json path, gap reason)."""
    plan = sc.build(s)
    c = s.cell_dir
    for d in SUBDIRS:
        (c / d).mkdir(parents=True, exist_ok=True)
    for rel, text in plan.files.items():
        path = c / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    base = _git_proj(c / "proj", c / "home")
    (c / "out/base.sha").write_text(base + "\n", encoding="utf-8")
    stem = "s0" if s.cell_id == "s0" else "runner"
    launch = {
        "cell": s.cell_id,
        "runner": s.runner,
        "arm": s.arm,
        "workflow": s.workflow,
        "gap": plan.gap,
        "model": plan.model,
        "argv": plan.argv,
        "env": plan.env,
        "pass_env": list(s.pass_env),
        "cwd": f"{c}/proj",
        "stdout": f"{c}/out/{stem}.json",
        "stderr": f"{c}/out/{stem}.err",
        "files": sorted(plan.files),
        "base_sha": base,
    }
    path = c / "out/launch.json"
    path.write_text(json.dumps(launch, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return path, plan.gap


def launch_command(s: sc.Spec) -> str:
    return f"{s.python} {HERE / 'launch_cell.py'} exec {s.cell_dir}"


def _count_in(fd: int) -> int:
    """Count KEY_PREFIX in an open file, one chunk in memory at a time."""
    n, tail = 0, b""
    while chunk := os.read(fd, SCAN_CHUNK):
        buf = tail + chunk
        n += buf.count(KEY_PREFIX)
        tail = buf[1 - len(KEY_PREFIX) :]  # too short to hold a whole prefix, so none is counted twice
    return n


def _scan_entry(path: Path) -> tuple[str | None, int]:
    """Return (SKIP_KINDS kind, 0) for an entry to skip, else (None, prefix count).

    Why: the entry can be swapped between the type check and the open, so the opened object decides (#13697).
    What: a known socket, FIFO or device is never opened. O_NONBLOCK keeps a swapped-in FIFO from blocking the
      open, and fstat classifies what was opened. A socket cannot be opened (ENXIO on Linux, EOPNOTSUPP on macOS);
      that error is a skip only when a second check finds a SKIP_KINDS entry, else it raises.
    Test: `test_file_swapped_for_a_fifo_after_the_check_is_skipped` and the socket, device and open-error tests.
    """
    if kind := SKIP_KINDS.get(stat.S_IFMT(path.stat().st_mode)):
        return kind, 0
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOCTTY)
    except OSError as exc:
        if exc.errno in (errno.ENXIO, errno.EOPNOTSUPP):
            if kind := SKIP_KINDS.get(stat.S_IFMT(path.stat().st_mode)):
                return kind, 0
        raise
    try:
        kind = SKIP_KINDS.get(stat.S_IFMT(os.fstat(fd).st_mode))
        return kind, 0 if kind else _count_in(fd)
    except OSError as exc:
        exc.filename = exc.filename or str(path)  # a descriptor error names no file
        raise
    finally:
        os.close(fd)


def key_prefix_scan(root: Path, live: bool, shown: str = "") -> tuple[int, list[str]]:
    """Count the provider key prefix under root; return (count, entries not read as `<kind> <shown><path>`).

    Why: this is a credential-leak check, so it must not fail open; live daemon sockets sit under step 0's root.
    What: reads every regular file. Skips only SKIP_KINDS and lists each one. While daemons run (`live`), an entry
      that is gone at the read (ENOENT) is listed as `vanished`; the final scan, with the daemons stopped, fails on
      it. Any other error, an unreadable directory or a missing root included, raises. No match is ever read out.
      Symlinks: one to a regular file is read through the link, and one to a SKIP_KINDS entry is skipped and
      listed. One to a directory is not followed: a target under root is walked at its own path, and one outside
      is not the cell's data. A dangling one gives ENOENT, so it is treated as a vanished file.
    Test: `KeyScanTests` in scripts/tool_study/tests/test_launcher.py.
    """
    n = 0
    not_read: list[str] = []

    def note(kind: str, path: Path) -> None:
        not_read.append(f"{kind} {shown}{_redact(str(path.relative_to(root)))}")

    def read_failed(exc: OSError) -> None:  # #13697: the one place that decides what a read error means
        if not live or not isinstance(exc, FileNotFoundError) or Path(exc.filename) == root:
            raise exc
        note("vanished", Path(exc.filename))

    for dirpath, _dirs, files in os.walk(root, onerror=read_failed):  # os.walk drops listing errors by default
        for f in files:
            path = Path(dirpath, f)
            try:
                kind, found = _scan_entry(path)
            except OSError as exc:
                read_failed(exc)
                continue
            n += found
            if kind:
                note(kind, path)
    return n, sorted(not_read)


def scan_roots(cell_dir: Path, launch: dict) -> dict[str, Path]:
    """The directories one cell's key scan reads, by label.

    Why: a sandboxed tm keeps its live config under `<sandbox>/home`, outside the directory of a row cell (#13697).
    What: the cell directory, and for tm the home tm resolves unless it lies under the cell directory (step 0), where
      the first walk reads it. `launch["env"]` is enough: `sc.build` refuses a passed name that is also a fixed one.
      `exec` creates that home before its first scan, so a missing or unreadable one raises in every scan.
    Test: `TmHomeScanTests` in scripts/tool_study/tests/test_launcher.py.
    """
    roots = {"cell directory": cell_dir}
    if launch["runner"] == "tm":
        home = sc.tm_launch_home(launch["env"])
        os.listdir(home)  # checked here too: under step 0's root a missing home would only be absent from the walk
        if not _under(home, cell_dir):
            roots["tm home"] = home
    return roots


def _report_scan(when: str, cell_dir: Path, launch: dict) -> tuple[int, list[str]]:
    """Scan and print the counts and every entry not read at once, so a later failure cannot hide them."""
    n = 0
    not_read: list[str] = []
    found: list[str] = []
    for label, root in scan_roots(cell_dir, launch).items():
        count, entries = key_prefix_scan(root, when != "final", "" if root == cell_dir else f"<{label}>/")
        n += count
        not_read += entries
        if count:
            found.append(f"key scan {when}: found key_prefix={count} in regular files of the {label}")
    gone = sum(1 for e in not_read if e.startswith("vanished "))
    print(f"key scan {when}: key_prefix={n} skipped={len(not_read) - gone} vanished={gone}")
    for line in found:
        print(line)
    for entry in not_read:
        print(f"key scan {when}: not read {entry!r}")
    return n, not_read


def run_final_scan(cell_dir: Path) -> int:
    """Scan a finished cell after the sandbox daemons have stopped (#13697). Writes nothing.

    Fails on a count above the `before` count in out/run.json, or when that count is not recorded.
    Test: `KeyScanTests` in scripts/tool_study/tests/test_launcher.py.
    """
    path = cell_dir / "out/run.json"
    run = json.loads(path.read_text(encoding="utf-8")) if path.is_file() else None
    before = run.get("key_prefix_before") if isinstance(run, dict) else None
    if type(before) is not int:
        return fail(f"no key-prefix `before` count recorded in {path}")
    launch = json.loads((cell_dir / "out/launch.json").read_text(encoding="utf-8"))
    n, _not_read = _report_scan("final", cell_dir, launch)
    if n > before:
        return fail(f"STOP: key-prefix count rose for {cell_dir} ({before} -> {n})", 4)
    return 0


def stage_tm_config(cell_dir: Path, env: dict[str, str]) -> None:
    """Put this cell's two tm config files under the home tm resolves from `env`; a no-op when that is the cell home.

    Why: cells of one row share the sandbox home, and tm and Claude Code add keys to both files during a run (#13697).
    What: replaces each file whole, so no key of an earlier cell stays and a symlink there is not written through.
      Both files are read first: a missing one raises instead of leaving the earlier cell's copy in place.
    Test: `StageTests` in scripts/tool_study/tests/test_launcher.py.
    """
    src = cell_dir / sc.TM_CONFIG
    dst = sc.tm_launch_home(env) / sc.TM_CONFIG_UNDER_HOME
    if dst.resolve() == src.resolve():
        return
    texts = {name: (src / name).read_bytes() for name in sc.TM_CONFIG_FILES}
    dst.mkdir(parents=True, exist_ok=True)
    for name, text in texts.items():
        tmp = dst / f"{name}.study-tmp"
        tmp.write_bytes(text)
        os.replace(tmp, dst / name)


def _write_run(path: Path, run: dict) -> None:
    """Replace out/run.json in one step, so a kill leaves the old or the new record, never a part."""
    tmp = path.with_suffix(".json.tmp")
    tmp.write_text(json.dumps(run, indent=2) + "\n", encoding="utf-8")
    os.replace(tmp, path)


def run_exec(cell_dir: Path) -> int:
    """Run one written cell; see the module doc.

    Why: a launch is paid, so a cell whose runner may have started must keep its record and never run again (#13697).
    What: out/run.json is created, exclusively, after the before scan and before the launch; its presence refuses
      a second exec. It is written again when the runner ends and after the after scan. `after_scan` is
      `not finished`, `ok` or `failed: <error>`; `key_prefix_after` is present only with `ok`.
      The tm config is staged before the before scan, so a failed copy launches nothing and leaves no record.
    Test: `StageTests` and `RunRecordTests` in scripts/tool_study/tests/test_launcher.py.
    """
    run_path = cell_dir / "out/run.json"
    launch = json.loads((cell_dir / "out/launch.json").read_text(encoding="utf-8"))
    if launch["gap"]:
        return fail(f"{launch['cell']} is a measurement gap and is not launched: {launch['gap']}", 3)
    ran = f"{launch['cell']} already ran or started (out/run.json exists); a cell runs once"
    if run_path.exists():
        return fail(ran)
    missing = [n for n in launch["pass_env"] if n not in os.environ]
    if missing:
        return fail(f"environment names not set: {', '.join(missing)}")
    env = dict(launch["env"])
    env.update({n: os.environ[n] for n in launch["pass_env"]})
    if launch["runner"] == "tm":
        stage_tm_config(cell_dir, env)
        cl.install_shim(cell_dir, launch, env)  # #13697: F6, F8 read from this cell's own launch record
    before, not_read_before = _report_scan("before", cell_dir, launch)
    (cell_dir / "out/start.stamp").write_text("", encoding="utf-8")
    start = time.time()
    run = {"cell": launch["cell"], "start": round(start, 3), "key_prefix_before": before}
    run.update({"scan_not_read_before": not_read_before, "after_scan": "not finished"})
    try:
        with open(run_path, "x", encoding="utf-8") as f:
            f.write(json.dumps(run, indent=2) + "\n")
    except FileExistsError:
        return fail(ran)
    with open(launch["stdout"], "wb") as out, open(launch["stderr"], "wb") as err:
        rc = subprocess.run(launch["argv"], env=env, cwd=launch["cwd"], stdout=out, stderr=err, check=False).returncode
    end = time.time()
    run.update({"rc": rc, "end": round(end, 3), "wall_s": round(end - start, 3)})
    _write_run(run_path, run)
    try:
        after, not_read_after = _report_scan("after", cell_dir, launch)
    except OSError as exc:
        _write_run(run_path, {**run, "after_scan": _redact(f"failed: {type(exc).__name__}: {exc}")})
        raise
    run.update({"key_prefix_after": after, "scan_not_read_after": not_read_after, "after_scan": "ok"})
    _write_run(run_path, run)
    print(f"{launch['cell']} rc={rc} wall_s={run['wall_s']} key_prefix before={before} after={after}")
    if after > before:
        return fail(f"STOP: key-prefix count rose for {cell_dir} ({before} -> {after})", 4)
    if rc != 0:
        return fail(f"{launch['cell']}: runner exited {rc}; see {launch['stderr']}", rc if 0 < rc < 256 else 1)
    return 0


def _add_common(p: argparse.ArgumentParser) -> None:
    p.add_argument("--run-root", required=True)
    p.add_argument("--repo", required=True, help="checkout holding scripts/tool_proxy")
    p.add_argument("--bin-dir", required=True, help="dir with claude, tcode, tm and the four servers")
    p.add_argument("--python", required=True)
    p.add_argument("--model", required=True)
    p.add_argument("--sandbox", help="default <run-root>/sb; must lie under the run root")
    p.add_argument("--tc-agent")
    p.add_argument("--capture-env", help=f"c2 and tm always set {sc.CAPTURE_SWITCH}; any other name is refused")
    p.add_argument("--pass-env", action="append", default=[], help="name passed from this environment")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="launch_cell.py")
    sub = ap.add_subparsers(dest="cmd", required=True)
    cell = sub.add_parser("cell")
    for flag in ("--runner", "--arm", "--workflow"):
        cell.add_argument(flag, required=True)
    _add_common(cell)
    _add_common(sub.add_parser("step0"))
    fx = sub.add_parser("fixture")
    fx.add_argument("--run-root", required=True)
    fx.add_argument("--sandbox")
    for name in ("exec", "final-scan", "cfgdir", "pidns"):
        sub.add_parser(name).add_argument("cell_dir")
    args = ap.parse_args(argv)
    try:
        if args.cmd == "exec":
            return run_exec(_abs(args.cell_dir, "cell_dir"))
        if args.cmd == "final-scan":
            return run_final_scan(_abs(args.cell_dir, "cell_dir"))
        if args.cmd == "cfgdir":  # #13697: F6, from this cell's own launch record only; no record fails
            try:
                cfg, runs = cl.cfgdir_fact(_abs(args.cell_dir, "cell_dir"))
            except cl.FactError as exc:
                return fail(f"FAIL {exc}", 5)
            print(f"F6 CLAUDE_CONFIG_DIR={cfg} launches={runs}")
            return 0
        if args.cmd == "pidns":  # #13697: F8, from the shim's own namespace read at each launch; any unread fails
            try:
                ns, runs, host = cl.pidns_fact(_abs(args.cell_dir, "cell_dir"))
            except cl.FactError as exc:
                return fail(f"FAIL {exc}", 5)
            print(f"F8 pidns=wrapped launches={runs} ns={ns} host_ns={host}")
            return 0
        if args.cmd == "fixture":
            root = _abs(args.run_root, "--run-root")
            sb = _abs(args.sandbox, "--sandbox") if args.sandbox else root / "sb"
            if not _under(sb, root):
                raise sc.SpecError(f"--sandbox must lie under the run root: {sb}")
            (sb / "fixture").mkdir(parents=True, exist_ok=True)
            for f in sorted(FIXTURE.glob("*.txt")):
                shutil.copyfile(f, sb / "fixture" / f.name)
            print(sb / "fixture")
            return 0
        if args.cmd == "step0":
            spec = make_spec(args, "s0", "tm", "b", "s0")
        else:
            spec = make_spec(
                args, sc.parse_cell(args.runner, args.arm, args.workflow), args.runner, args.arm, args.workflow
            )
        _path, gap = write_cell(spec)
    except sc.SpecError as exc:
        return fail(str(exc))
    except (OSError, subprocess.CalledProcessError, ValueError, KeyError) as exc:
        return fail(f"{type(exc).__name__}: {exc}", 1)
    if gap:
        print(f"GAP {spec.cell_id}: {gap}")
        return 0
    print(launch_command(spec))
    return 0


if __name__ == "__main__":
    sys.exit(main())
