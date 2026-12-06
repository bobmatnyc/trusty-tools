#!/usr/bin/env python3
"""tutorial_sandbox.py — run a trustytools.dev tutorial's command steps in a sandbox.

Why: every published tutorial step must be proven on macOS and on Linux (owner
  ruling: "all tutorials are tested in a sandboxed environment on Mac and
  Linux"). A step copied by hand into a terminal proves nothing repeatable and
  writes into the checker's own home.
What: reads a tutorial (website/src/content/articles/<slug>.md) and runs only
  its ```bash fences, in document order, in ONE bash session, so `cd` and
  exported variables carry from step to step. Each step runs under `set -e`
  with stdin from /dev/null. A ```bash fence whose preceding non-blank line is
  exactly `On macOS:` or `On Linux:` runs on that platform only; every other
  fence (```text, ```markdown, ...) never runs. The run stops at the first
  step that exits non-zero, that ends the shell, or that outlives
  --step-timeout.
  Environment: a fresh root from mkdtemp under /tmp. The session gets a clean
  environment (the env -i set, passed as the exec environment so a passed
  value never reaches an argv): HOME, CARGO_HOME, RUSTUP_HOME, XDG_*, TMPDIR
  and TMUX_TMPDIR inside the root, a minimal PATH, and TUTORIAL_TMUX_SOCKET,
  a unique `tmux -L` name. --pass-env NAME copies NAME from the caller's
  environment by name.
  --platform mac: macOS only. The session runs under sandbox-exec with a
  profile that denies file writes outside the root and /dev, denies reads of
  ~/Library/Keychains and of any ".env.local" file, and denies exec of
  /bin/launchctl (a step must not register a job in the real user's launchd
  domain). Network is allowed. That write denial is the guard; the host
  check is its backstop. The watched host paths (DEFAULT_WATCH, plus each
  --watch; `~/` is the password-database home) are listed with size and
  mtime before and after; any difference fails the run. DEFAULT_WATCH holds
  the install and config paths a leaked step would write, and in
  ~/.trusty-mpm only the config and project-registry files: a live host
  daemon rewrites its logs, sockets, pid files and session state every few
  seconds, so watching all of ~/.trusty-mpm failed every run.
  --platform linux: Linux only, and only inside a container (/.dockerenv or
  /run/.containerenv). Same session and environment, no sandbox-exec, no host
  check: the container is the sandbox.
  Teardown: tmux servers under TMUX_TMPDIR are killed by socket path, the
  session's process group is killed, processes still holding files in the
  root (macOS, lsof) are named and sent TERM by pid, and the root is removed
  by its recorded literal path unless --keep.
  Output: <out>/transcript.json with, per step, the heading, command, exit
  code, combined stdout+stderr (head and tail kept, --max-output bytes), and
  duration. The value of every environment variable whose name matches
  TOKEN|SECRET|KEY|PASSWORD (any case, value of 4+ chars) is replaced with
  [REDACTED:<name>] everywhere in the transcript. stdout gets one line:
    Checked on tm <version|n/a>, <OS name> <OS version> <arch>
  where the version is `tm --version` of a `tm` installed inside the root.
  --plan prints which fences would run on --platform and runs nothing.
Usage: tutorial_sandbox.py TUTORIAL.md --platform mac|linux --out DIR
         [--pass-env NAME]... [--watch PATH]... [--step-timeout S]
         [--max-output BYTES] [--keep] [--plan]
Exit: 0 every step passed; 1 a step failed, a watched host path changed, or
  a process outlived the run; 2 usage or environment refusal.
Test: scripts/tutorial_sandbox_selftest.sh
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import platform as pyplatform
import pwd
import re
import secrets
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path

SECRET_NAME = re.compile(r"TOKEN|SECRET|KEY|PASSWORD", re.IGNORECASE)
MIN_SECRET_LEN = 4
FENCE_OPEN = re.compile(r"^ {0,3}(`{3,}|~{3,})\s*([^\s`]*)")
PLATFORM_MARKERS = {"On macOS:": "mac", "On Linux:": "linux"}
DONE = "__TS_DONE__"
# The ~/.trusty-mpm files are tm's config (core/config.rs), the project
# registry (project/worktree_policy.rs REGISTRY_DIR_NAME), the alias store
# (core/project_aliases.rs) and the standalone registry (core/standalone/registry.rs).
DEFAULT_WATCH = [
    "~/.cargo/bin", "~/.local/bin", "/usr/local/bin", "~/.config/trusty*",
    "~/.trusty-mpm/config.toml", "~/.trusty-mpm/project-registry/projects.json",
    "~/.trusty-mpm/project-paths.json", "~/.trusty-mpm/registry.json",
]
ROOT_PREFIX = "tutorial-sandbox."

PROFILE = """(version 1)
(allow default)
(deny file-write*)
(allow file-write* (subpath (param "ROOT")) (subpath "/dev"))
(deny file-read* (subpath (param "KEYCHAINS")) (regex #"/\\.env\\.local$"))
(deny process-exec (literal "/bin/launchctl"))
"""

# The session prelude. __ts_step sources one step file under set -e: a failing
# command ends the shell with its status, which the runner reads as the step's
# exit code. A step that turns set -e off still reports its last status.
PRELUDE = """__ts_envdump() {
  local n
  for n in $(compgen -e); do printf '%s=%s\\0' "$n" "${!n}"; done > "$1"
}
__ts_step() {
  set -e
  . "$1" >"$2" 2>&1 </dev/null
  __ts_rc=$?
  set +e
  __ts_envdump "$3"
  printf '__TS_DONE__ %s\\n' "$__ts_rc"
}
trap '__ts_envdump "RUNNER/env-exit"' EXIT
printf '__TS_DONE__ 0\\n'
"""


class Refusal(Exception):
    """A usage or environment problem: exit 2."""


@dataclass
class Block:
    """One ```bash fence: its 1-based line, governing heading and platform."""

    index: int
    line: int
    heading: str
    platform: str | None
    code: str


@dataclass
class StepResult:
    index: int
    line: int
    heading: str
    platform: str | None
    status: str
    command: str
    exit_code: int | None = None
    duration_s: float | None = None
    output: str = ""
    output_truncated_bytes: int = 0
    note: str = ""


@dataclass
class Sandbox:
    """The temp root and the session environment built inside it."""

    root: Path
    platform: str
    env: dict[str, str] = field(default_factory=dict)

    @property
    def runner(self) -> Path:
        return self.root / "runner"

    @property
    def home(self) -> Path:
        return self.root / "home"


def parse_blocks(text: str) -> list[Block]:
    """Return every ```bash fence in document order, with heading and platform.

    Front matter, other fence languages and fences nested in a longer fence are
    skipped. The platform is set when the last non-blank line before the fence
    is exactly a PLATFORM_MARKERS key.
    """
    lines = text.splitlines()
    i, blocks, heading, prev = 0, [], "", ""
    if lines and lines[0].strip() == "---":
        i = next((k + 1 for k in range(1, len(lines)) if lines[k].strip() == "---"), 0)
    while i < len(lines):
        line = lines[i]
        m = FENCE_OPEN.match(line)
        if not m:
            if line.startswith("## "):
                heading = line[3:].strip()
            if line.strip():
                prev = line.strip()
            i += 1
            continue
        fence, lang, start = m.group(1), m.group(2).lower(), i + 1
        close = re.compile(r"^ {0,3}" + re.escape(fence[0]) + "{" + str(len(fence)) + r",}\s*$")
        i += 1
        body = []
        while i < len(lines) and not close.match(lines[i]):
            body.append(lines[i])
            i += 1
        i += 1
        if lang == "bash":
            blocks.append(Block(len(blocks) + 1, start, heading,
                                PLATFORM_MARKERS.get(prev), "\n".join(body) + "\n"))
        prev = ""
    return blocks


def real_home() -> Path:
    """The password-database home, never $HOME."""
    return Path(pwd.getpwuid(os.getuid()).pw_dir)


def secret_values(env: dict[str, str]) -> dict[str, str]:
    """Map value -> name for every secret-named variable worth redacting."""
    return {v: k for k, v in env.items() if SECRET_NAME.search(k) and len(v) >= MIN_SECRET_LEN}


def redact(text: str, values: dict[str, str]) -> str:
    """Replace every secret value (longest first) with [REDACTED:<name>]."""
    for value in sorted(values, key=len, reverse=True):
        text = text.replace(value, f"[REDACTED:{values[value]}]")
    return text


def read_bounded(path: Path, limit: int) -> tuple[str, int]:
    """Return (text, bytes dropped): the whole file, or its head and tail."""
    try:
        data = path.read_bytes()
    except FileNotFoundError:
        return "", 0
    if len(data) <= limit:
        return data.decode("utf-8", "replace"), 0
    half = limit // 2
    dropped = len(data) - 2 * half
    text = (data[:half].decode("utf-8", "replace")
            + f"\n[... {dropped} bytes truncated ...]\n"
            + data[-half:].decode("utf-8", "replace"))
    return text, dropped


def read_envdump(path: Path) -> dict[str, str]:
    """Parse a NUL-separated NAME=value dump written by __ts_envdump."""
    try:
        raw = path.read_bytes().decode("utf-8", "replace")
    except FileNotFoundError:
        return {}
    pairs = (item.split("=", 1) for item in raw.split("\0") if "=" in item)
    return {k: v for k, v in pairs}


def snapshot(patterns: list[str], home: Path) -> dict[str, tuple[str, int, int]]:
    """List each watched path, and everything under a watched directory.

    Returns path -> (kind, size, mtime_ns). A pattern may name a file, a
    directory or a glob; one matching nothing contributes nothing, so a path
    created during the run shows up as added.
    """
    out: dict[str, tuple[str, int, int]] = {}

    def record(p: str) -> None:
        try:
            st = os.lstat(p)
        except OSError:
            return
        kind = "d" if os.path.isdir(p) and not os.path.islink(p) else "f"
        out[p] = (kind, st.st_size, st.st_mtime_ns)

    for pat in patterns:
        expanded = str(home) + pat[1:] if pat.startswith("~/") else pat
        for top in sorted(glob.glob(expanded)):
            record(top)
            for dirpath, dirnames, filenames in os.walk(top):
                for name in dirnames + filenames:
                    record(os.path.join(dirpath, name))
    return out


def diff_snapshots(before: dict, after: dict) -> list[str]:
    """Return one `+ path`, `- path` or `~ path` line per difference, sorted."""
    changes = [f"- {p}" for p in before if p not in after]
    changes += [f"+ {p}" for p in after if p not in before]
    changes += [f"~ {p}" for p in before if p in after and before[p] != after[p]]
    return sorted(changes, key=lambda c: c[2:])


def os_label(platform: str) -> str:
    """`macOS 26.6.2 arm64` or `Ubuntu 24.04 x86_64`."""
    arch = pyplatform.machine()
    if platform == "mac":
        ver = subprocess.run(["sw_vers", "-productVersion"], capture_output=True,
                             text=True, check=False).stdout.strip() or "unknown"
        return f"macOS {ver} {arch}"
    fields: dict[str, str] = {}
    try:
        for line in Path("/etc/os-release").read_text().splitlines():
            if "=" in line:
                k, v = line.split("=", 1)
                fields[k] = v.strip().strip('"')
    except OSError:
        pass
    return f"{fields.get('NAME', 'Linux')} {fields.get('VERSION_ID', 'unknown')} {arch}"


def make_sandbox(platform: str, pass_env: list[str]) -> Sandbox:
    """Create the root, its directories, the session environment and files."""
    root = Path(os.path.realpath(tempfile.mkdtemp(prefix=ROOT_PREFIX, dir="/tmp")))
    sb = Sandbox(root, platform)
    home = sb.home
    dirs = {"HOME": home, "CARGO_HOME": home / ".cargo", "RUSTUP_HOME": home / ".rustup",
            "XDG_CONFIG_HOME": home / ".config", "XDG_DATA_HOME": home / ".local/share",
            "XDG_CACHE_HOME": home / ".cache", "XDG_STATE_HOME": home / ".local/state",
            "XDG_RUNTIME_DIR": root / "run", "TMPDIR": root / "tmp",
            "TMUX_TMPDIR": root / "tmux"}
    for d in list(dirs.values()) + [sb.runner]:
        d.mkdir(parents=True, exist_ok=True, mode=0o700)
    path = [str(home / ".cargo/bin"), str(home / ".local/bin")]
    if platform == "mac":
        path += ["/opt/homebrew/bin", "/usr/local/bin"]
    path += ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
    user = pwd.getpwuid(os.getuid()).pw_name
    sb.env = {k: str(v) for k, v in dirs.items()}
    sb.env.update({"PATH": ":".join(path), "USER": user, "LOGNAME": user,
                   "SHELL": "/bin/bash", "TERM": "dumb",
                   "LANG": "en_US.UTF-8" if platform == "mac" else "C.UTF-8",
                   "TUTORIAL_TMUX_SOCKET": "tutorial-" + secrets.token_hex(6)})
    for name in pass_env:
        sb.env[name] = os.environ[name]
    (sb.runner / "prelude.sh").write_text(PRELUDE.replace("RUNNER", str(sb.runner)))
    if platform == "mac":
        (sb.runner / "sandbox.sb").write_text(PROFILE)
    return sb


def shell_argv(sb: Sandbox, *extra: str) -> list[str]:
    """bash, wrapped in sandbox-exec on macOS."""
    argv = ["/bin/bash", "--noprofile", "--norc", *extra]
    if sb.platform != "mac":
        return argv
    return ["/usr/bin/sandbox-exec", "-D", f"ROOT={sb.root}",
            "-D", f"KEYCHAINS={real_home() / 'Library/Keychains'}",
            "-f", str(sb.runner / "sandbox.sb"), *argv]


class Session:
    """One long-lived bash process; steps are sourced into it in turn."""

    def __init__(self, sb: Sandbox) -> None:
        self.sb = sb
        self.log = open(sb.runner / "shell.log", "wb")
        self.proc = subprocess.Popen(shell_argv(sb), stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE, stderr=self.log,
                                     env=sb.env, cwd=sb.home, start_new_session=True)
        self.buf = b""
        self._send(f". {sb.runner / 'prelude.sh'}\n")
        if self._wait_done(30.0) != 0:
            raise Refusal("the sandboxed shell did not start; see runner/shell.log")

    def _send(self, line: str) -> None:
        assert self.proc.stdin is not None
        self.proc.stdin.write(line.encode())
        self.proc.stdin.flush()

    def _wait_done(self, timeout: float) -> int | None:
        """Read the control channel until a DONE line; None on EOF or timeout."""
        assert self.proc.stdout is not None
        fd, deadline = self.proc.stdout.fileno(), time.monotonic() + timeout
        while b"\n" not in self.buf:
            left = deadline - time.monotonic()
            if left <= 0 or not select.select([fd], [], [], left)[0]:
                raise TimeoutError
            chunk = os.read(fd, 4096)
            if not chunk:
                return None
            self.buf += chunk
        line, self.buf = self.buf.split(b"\n", 1)
        parts = line.decode("utf-8", "replace").split()
        if len(parts) == 2 and parts[0] == DONE:
            return int(parts[1])
        return self._wait_done(max(deadline - time.monotonic(), 0.01))

    def run(self, block: Block, timeout: float, limit: int) -> StepResult:
        n = block.index
        script, out, envf = (self.sb.runner / f"step-{n}.{s}" for s in ("sh", "out", "env"))
        script.write_text(block.code)
        res = StepResult(n, block.line, block.heading, block.platform, "pass", block.code)
        start = time.monotonic()
        try:
            self._send(f"__ts_step {script} {out} {envf}\n")
            res.exit_code = self._wait_done(timeout)
            if res.exit_code is None:
                res.exit_code = self.proc.wait(timeout=10)
                res.note = "a command failed under set -e"
                if res.exit_code == 0:
                    res.status, res.note = "fail", "the step ended the shell (exit or exec)"
        except TimeoutError:
            self.kill()
            res.exit_code, res.note = 124, f"timed out after {timeout:g}s"
        except BrokenPipeError:
            res.exit_code = self.proc.wait(timeout=10)
            res.note = "the shell had already exited"
            res.status = "fail"
        res.duration_s = round(time.monotonic() - start, 3)
        if res.exit_code != 0:
            res.status = "fail"
        res.output, res.output_truncated_bytes = read_bounded(out, limit)
        return res

    def kill(self) -> None:
        """Kill the session's process group (its leader pid was recorded at start)."""
        for sig in (signal.SIGTERM, signal.SIGKILL):
            if self.proc.poll() is not None and sig == signal.SIGKILL:
                break
            try:
                os.killpg(self.proc.pid, sig)
            except ProcessLookupError:
                break
            try:
                self.proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                continue

    def close(self) -> None:
        if self.proc.poll() is None and self.proc.stdin is not None:
            try:
                self.proc.stdin.close()
                self.proc.wait(timeout=10)
            except (BrokenPipeError, subprocess.TimeoutExpired):
                pass
        self.kill()
        self.log.close()


def tm_version(sb: Sandbox) -> str:
    """`tm --version` of a tm installed inside the root, else n/a."""
    probe = 't=$(command -v tm) || exit 3; printf "%s\\n" "$t"; tm --version'
    try:
        r = subprocess.run(shell_argv(sb, "-c", probe), env=sb.env, cwd=sb.home,
                           capture_output=True, text=True, timeout=60, check=False)
    except subprocess.TimeoutExpired:
        return "n/a"
    lines = r.stdout.split("\n")
    if r.returncode != 0 or len(lines) < 2 or not lines[0].startswith(str(sb.root) + "/"):
        return "n/a"
    words = lines[1].split()
    return words[-1] if words else "n/a"


def teardown(sb: Sandbox) -> list[str]:
    """Stop the root's tmux servers and stray holders; return a note per pid."""
    notes: list[str] = []
    tmux = shutil.which("tmux", path=sb.env["PATH"])
    for sock in sorted(Path(sb.env["TMUX_TMPDIR"]).glob("tmux-*/*")):
        if tmux and sock.is_socket():
            subprocess.run([tmux, "-S", str(sock), "kill-server"], env={"PATH": sb.env["PATH"]},
                           capture_output=True, timeout=10, check=False)
    if sb.platform == "mac":
        r = subprocess.run(["/usr/sbin/lsof", "-t", "+D", str(sb.root)],
                           capture_output=True, text=True, timeout=120, check=False)
        for pid in sorted({int(p) for p in r.stdout.split() if p.isdigit()} - {os.getpid()}):
            notes.append(f"pid {pid} still held files under the root; sent TERM")
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
    return notes


def remove_root(root: Path) -> None:
    """Remove the recorded root by its literal path, after checking its shape."""
    if root.parent != Path(os.path.realpath("/tmp")) or not root.name.startswith(ROOT_PREFIX):
        raise Refusal(f"refusing to remove unexpected root {root}")

    def unlock(func, path, _exc):  # type: ignore[no-untyped-def]
        os.chmod(path, 0o700)
        func(path)

    shutil.rmtree(root, onerror=unlock)


def parse_args(argv: list[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Run a tutorial's ```bash steps in a sandbox.")
    p.add_argument("tutorial", type=Path)
    p.add_argument("--platform", choices=["mac", "linux"], required=True)
    p.add_argument("--out", type=Path)
    p.add_argument("--pass-env", action="append", default=[], metavar="NAME")
    p.add_argument("--watch", action="append", metavar="PATH")
    p.add_argument("--step-timeout", type=float, default=900.0)
    p.add_argument("--max-output", type=int, default=16384)
    p.add_argument("--keep", action="store_true")
    p.add_argument("--plan", action="store_true")
    return p.parse_args(argv)


def check_host(args: argparse.Namespace) -> None:
    if args.platform == "mac" and sys.platform != "darwin":
        raise Refusal("--platform mac runs on macOS only")
    if args.platform == "linux":
        if not sys.platform.startswith("linux"):
            raise Refusal("--platform linux runs on Linux only")
        if not (os.path.exists("/.dockerenv") or os.path.exists("/run/.containerenv")):
            raise Refusal("--platform linux runs only inside a disposable container")
    if args.out is None:
        raise Refusal("--out DIR is required")
    for name in args.pass_env:
        if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name) or name not in os.environ:
            raise Refusal(f"--pass-env {name}: not a set environment variable")


def run(args: argparse.Namespace) -> int:
    blocks = parse_blocks(args.tutorial.read_text())
    if args.plan:
        for b in blocks:
            verdict = "run" if b.platform in (None, args.platform) else "skip"
            print(f"{verdict} step {b.index} line {b.line} [{b.platform or 'all'}] {b.heading}")
        return 0
    check_host(args)
    args.out.mkdir(parents=True, exist_ok=True)
    watch = DEFAULT_WATCH + (args.watch or []) if args.platform == "mac" else []
    before = snapshot(watch, real_home())
    sb = make_sandbox(args.platform, args.pass_env)
    results: list[StepResult] = []
    failed: StepResult | None = None
    secrets_seen = secret_values(sb.env)
    session = Session(sb)
    try:
        for b in blocks:
            base = StepResult(b.index, b.line, b.heading, b.platform, "", b.code)
            if b.platform not in (None, args.platform):
                base.status = "skipped-platform"
            elif failed is not None:
                base.status = "not-run"
            else:
                base = session.run(b, args.step_timeout, args.max_output)
                secrets_seen.update(secret_values(read_envdump(sb.runner / f"step-{b.index}.env")))
                failed = base if base.status == "fail" else None
            results.append(base)
    finally:
        session.close()
    secrets_seen.update(secret_values(read_envdump(sb.runner / "env-exit")))
    version = tm_version(sb)
    leftovers = teardown(sb)
    changed = diff_snapshots(before, snapshot(watch, real_home())) if watch else []
    summary = f"Checked on tm {version}, {os_label(args.platform)}"
    ok = failed is None and not changed and not leftovers
    for r in results:
        r.command, r.output = redact(r.command, secrets_seen), redact(r.output, secrets_seen)
    transcript = {
        "tutorial": str(args.tutorial), "platform": args.platform, "summary": summary,
        "result": "pass" if ok else "fail", "tm_version": version,
        "failed_step": None if failed is None else {"index": failed.index, "heading": failed.heading,
                                                    "exit_code": failed.exit_code},
        "host_check": {"watched": watch, "changed": changed[:200], "changed_count": len(changed)},
        "leftover_processes": leftovers, "root": str(sb.root), "root_kept": args.keep,
        "steps": [r.__dict__ for r in results],
    }
    (args.out / "transcript.json").write_text(json.dumps(transcript, indent=2) + "\n")
    if failed is not None:
        print(f"FAIL: step {failed.index} (line {failed.line}, '{failed.heading}') "
              f"exited {failed.exit_code}. {failed.note}".rstrip(), file=sys.stderr)
    if changed:
        print(f"FAIL: {len(changed)} watched host path(s) changed, first: {changed[0]}",
              file=sys.stderr)
    for note in leftovers:
        print(f"FAIL: {note}", file=sys.stderr)
    if args.keep:
        print(f"kept root: {sb.root}", file=sys.stderr)
    else:
        remove_root(sb.root)
    print(summary)
    return 0 if ok else 1


def main(argv: list[str]) -> int:
    try:
        return run(parse_args(argv))
    except Refusal as exc:
        print(f"tutorial_sandbox: refused: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
