#!/usr/bin/env python3
"""tutorial_sandbox.py — run a trustytools.dev tutorial's command steps in a sandbox.

Why: every published tutorial step must be proven on macOS and on Linux (owner
  ruling: "all tutorials are tested in a sandboxed environment on Mac and
  Linux"). A step copied by hand into a terminal proves nothing repeatable and
  writes into the checker's own home.
What: reads a tutorial (website/src/content/articles/<slug>.md) and runs only its ```bash
  fences, in document order, in ONE bash session, so `cd` and exported variables carry
  from step to step. Each step runs under `set -e` with stdin from /dev/null. A ```bash
  fence whose preceding non-blank line is exactly `On macOS:` or `On Linux:` runs on that
  platform only; every other fence (```text, ```markdown, ...) never runs. A fence the
  parser cannot classify (```bash{1}, ```bash title=x, a ```bash fence indented 4+
  columns) is refused, never skipped, and so is a tutorial with no step to run on
  --platform. The run stops at the first step that exits non-zero, that ends the shell,
  or that outlives --step-timeout (status "timeout", not a wrong exit).
  Expected exit (#13251): an HTML comment `<!-- tutorial-exit: 1 -->` (or `0,1`, codes
  0-255) as the last non-blank line above a ```bash fence, or above its `On macOS:` line,
  declares the exits that pass; the site renders nothing for it. Such a step runs in the
  same shell with set -e off: every command in it runs, its exit is its last command's
  status, and a `cd`, variable or function it sets carries to later steps as for any step.
  An `exit` in it still ends the shell. Any other exit fails the run. A comment
  that no ```bash fence follows, or a malformed one, is refused (exit 2).
  Environment: a fresh root from mkdtemp, HOME <root>/h: /Users/Shared/.tsb/t.XXXXXXXX on
  macOS (HOME's length never depends on the user's home), ~/.tsb/t.XXXXXXXX on Linux (~ is
  the password-database home). .tsb is made 0700 and must be this user's own directory.
  Neither is a temp root tm calls ephemeral (is_ephemeral_build_path), so a tm a step
  installs keeps its hooks. The longest daemon socket under HOME must fit sun_path with 8
  bytes spare. Both refusals come before any step (private_dir, socket_budget_error). The
  session gets a clean environment (the env -i set, passed as the exec environment so a
  passed value never reaches an argv): HOME, CARGO_HOME, RUSTUP_HOME, XDG_*, TMPDIR and
  TMUX_TMPDIR inside the root, a minimal PATH, and TUTORIAL_TMUX_SOCKET, a unique `tmux -L`
  name. --pass-env NAME copies NAME from the caller's environment; its value is 4+ chars.
  --platform mac: macOS only. The session runs under sandbox-exec with a
  profile that denies file writes outside the root, /dev and this user's
  Darwin temp dir (macOS mktemp writes there and ignores TMPDIR); denies reads
  of ~/Library/Keychains and of any ".env.local" file; denies the Mach
  services securityd (com.apple.SecurityServer) and secd
  (com.apple.securityd.xpc), which read the keychain files for their caller;
  denies launchd job creation (job-creation: launchd refuses a job from any
  client in this sandbox) and exec of /bin/launchctl. Network is allowed. That
  write denial is the guard; the host check is its backstop. The watched host
  paths (default_watch(), plus each --watch; `~/` is the password-database home)
  are listed with size and mtime before and after; any difference fails the
  run. default_watch() holds the install and config paths a leaked step would
  write, and in tm's state folder (the install resolver's mpm_dir, resolved
  against the real home) only the config and project-registry files: a live
  host daemon rewrites its logs, sockets, pid files and session state every
  few seconds, so watching the whole folder failed every run.
  --platform linux: Linux only, and only inside a container (/.dockerenv or
  /run/.containerenv). Same session and environment, no sandbox-exec, no host
  check: the container is the sandbox. Run it on the Linux build host,
  never on the Mac, from a directory holding the tutorial and the two runner
  files, in a derived image (docker/tutorial-sandbox/Dockerfile: python3,
  curl, ca-certificates, git, tmux, non-root user `reader`). Build, then pin
  the image by the built image's digest:
    docker build -t tm-dogfood-tut:<tag> -f docker/tutorial-sandbox/Dockerfile \\
      docker/tutorial-sandbox
    docker image inspect --format '{{index .RepoDigests 0}}' tm-dogfood-tut:<tag>
  Run it by that digest (<image> below); no apt or root step at run time:
    docker run --rm --name tm-dogfood-tut-<run> --cpus 4 --memory 8g \\
      --network bridge --user reader \\
      -v "$PWD/tutorial.md:/work/tutorial.md:ro" \\
      -v "$PWD/tutorial_sandbox.py:/work/tutorial_sandbox.py:ro" \\
      -v "$PWD/lib/tutorial_steps.py:/work/lib/tutorial_steps.py:ro" \\
      [-e GH_TOKEN] <image> sh -c \\
      'python3 /work/tutorial_sandbox.py /work/tutorial.md --platform linux \\
         --out "$HOME/out" --set-env TRUSTY_YES=1 [--pass-env GH_TOKEN]; rc=$?;
       cat "$HOME/out/transcript.json" >&2; exit $rc'
  Never add --network host, -p/-P, --privileged, the docker socket or any credential
  mount; GH_TOKEN goes in by name with `-e GH_TOKEN`, and only for a tutorial that needs it.
  --set-env NAME=VALUE (repeatable) puts a non-secret setting, such as TRUSTY_YES=1 for an
  unattended install, into the step environment as given. Its value is never redacted and
  the transcript lists it under "settings". A NAME that --pass-env also names, a malformed
  argument, or a NAME matching TOKEN|SECRET|KEY|PASSWORD is refused (exit 2): secrets go
  through --pass-env. Either flag naming a variable the sandbox sets itself (HOME,
  TMUX_TMPDIR, ...) is refused too.
  Teardown: tmux servers under TMUX_TMPDIR are killed by socket path, the
  session's process group gets TERM and then, always, KILL; processes still
  holding files in the root (macOS, lsof) are named and sent TERM by pid, and
  an lsof that fails or times out fails the run. The root is removed by its
  recorded literal path unless --keep, also when startup fails; a root that
  cannot be removed is reported with its path.
  Output: <out>/transcript.json (every path under the password-database home is written as
  ~/..., so the file carries no account name) with, per step, the heading, command, exit
  code (exit_code, null on a timeout), its declared expected_exit (null: only 0 passes),
  combined stdout+stderr (head and tail kept, --max-output bytes), and duration. Every
  --pass-env value, whatever its name, and the value of every variable whose name matches
  TOKEN|SECRET|KEY|PASSWORD (any case, value of 4+ chars) is replaced with [REDACTED:<name>]
  in the full output BEFORE it is cut to --max-output; the runner's env dumps are deleted
  and its step output files rewritten redacted, so --keep leaves no unredacted copy of either.
  Only when every step for --platform ran and passed, no watched path changed
  and no process outlived the run does stdout get its one line:
    Checked on tm <version|n/a>, <OS name> <OS version> <arch>
  where the version is `tm --version` of a `tm` installed inside the root.
  Skip (#13251): `<!-- tutorial-skip: <reason> -->`, placed as tutorial-exit is, marks a step
  run by hand: it never runs, counts as neither passed nor failed, and the transcript lists it
  (status "skipped-marker", skip_reason). Setup: `<!-- tutorial-setup: <reason> -->`, placed
  the same way, marks a sandbox stand-in for work a skipped step does by hand. It runs and
  counts as any step; --plan and the transcript label it (kind "setup", setup_reason). The
  site drops it with its fence. Setup with tutorial-exit is allowed: the stand-in declares its
  exit. tutorial-skip with tutorial-exit or tutorial-setup is refused (exit 2).
  --plan prints each fence's verdict (run, setup, skip) on --platform; runs nothing.
Usage: tutorial_sandbox.py TUTORIAL.md --platform mac|linux --out DIR
         [--pass-env NAME]... [--set-env NAME=VALUE]... [--watch PATH]... [--step-timeout S]
         [--max-output BYTES] [--keep] [--plan]
Exit: 0 every step passed; 1 a step failed, a watched host path changed, or
  a process outlived the run; 2 usage, tutorial or environment refusal.
  Parser, redaction, host snapshot, socket budget: scripts/lib/tutorial_steps.py; copy both.
Test: scripts/tutorial_sandbox_selftest.sh
"""

from __future__ import annotations

import argparse
import json
import os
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

sys.path.insert(0, str(Path(__file__).resolve().parent / "lib"))
import tutorial_steps as steps  # noqa: E402
from tutorial_steps import (MIN_SECRET_LEN, PRELUDE, PROFILE, Block, FenceError,  # noqa: E402
    StepResult, diff_snapshots, home_relative, judge, os_label, parse_blocks, parse_set_env,
    read_envdump, record, redact, scrub_runner, secret_values, snapshot, step_output, plan_lines)

DONE = "__TS_DONE__"
# The tm state files are tm's config (core/config.rs), the project
# registry (project/worktree_policy.rs REGISTRY_DIR_NAME), the alias store
# (core/project_aliases.rs) and the standalone registry (core/standalone/registry.rs).
MPM_WATCH_FILES = ("config.toml", "project-registry/projects.json", "project-paths.json", "registry.json")
STATIC_WATCH = ["~/.cargo/bin", "~/.local/bin", "/usr/local/bin", "~/.config/trusty*"]


def default_watch() -> list[str]:
    """The default host-check watch list; tm's state files come from install_paths, resolved
    against the real (password-database) home and listed as `~/...`. Imported here: the Linux
    container ships only tutorial_steps.py and never reaches this (no host check there)."""
    import install_paths  # scripts/lib, on sys.path above
    home = str(real_home())
    mpm = install_paths.resolve_with(os.environ.get, home).mpm_dir()
    if mpm == home or mpm.startswith(home + os.sep):
        mpm = "~" + mpm[len(home):]
    return STATIC_WATCH + [mpm + "/" + f for f in MPM_WATCH_FILES]


# Short names keep every daemon socket under HOME inside sun_path.
SANDBOX_DIR = ".tsb"
ROOT_PREFIX = "t."

class Refusal(Exception):
    """A usage or environment problem: exit 2."""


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
        return self.root / "h"


def real_home() -> Path:
    """The password-database home, never $HOME."""
    return Path(pwd.getpwuid(os.getuid()).pw_dir)


def sandbox_parent() -> Path:
    """The one directory roots are made in: /Users/Shared/.tsb on macOS, else ~/.tsb (physical)."""
    if sys.platform == "darwin":
        return Path("/Users/Shared/.tsb")
    return Path(os.path.realpath(real_home())) / SANDBOX_DIR


def make_sandbox(platform: str, pass_env: list[str], settings: dict[str, str]) -> Sandbox:
    """Create the root, its directories, the session environment and files.

    The root is removed again if anything after mkdtemp fails.
    """
    parent = sandbox_parent()
    if err := steps.private_dir(parent):  # 0700, this user's own
        raise Refusal(err)
    root = Path(os.path.realpath(tempfile.mkdtemp(prefix=ROOT_PREFIX, dir=parent)))
    try:
        sb = Sandbox(root, platform)
        if err := steps.socket_budget_error(str(sb.home), platform):
            raise Refusal(err)
        return populate(sb, pass_env, settings)
    except BaseException:
        remove_root(root)
        raise


def populate(sb: Sandbox, pass_env: list[str], settings: dict[str, str]) -> Sandbox:
    home, root = sb.home, sb.root
    dirs = {"HOME": home, "CARGO_HOME": home / ".cargo", "RUSTUP_HOME": home / ".rustup",
            "XDG_CONFIG_HOME": home / ".config", "XDG_DATA_HOME": home / ".local/share",
            "XDG_CACHE_HOME": home / ".cache", "XDG_STATE_HOME": home / ".local/state",
            "XDG_RUNTIME_DIR": root / "run", "TMPDIR": root / "tmp",
            "TMUX_TMPDIR": root / "tmux"}
    for d in list(dirs.values()) + [sb.runner]:
        d.mkdir(parents=True, exist_ok=True, mode=0o700)
    path = [str(home / ".cargo/bin"), str(home / ".local/bin")]
    if sb.platform == "mac":
        path += ["/opt/homebrew/bin", "/usr/local/bin"]
    path += ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
    user = pwd.getpwuid(os.getuid()).pw_name
    sb.env = {k: str(v) for k, v in dirs.items()}
    sb.env.update({"PATH": ":".join(path), "USER": user, "LOGNAME": user,
                   "SHELL": "/bin/bash", "TERM": "dumb",
                   "LANG": "en_US.UTF-8" if sb.platform == "mac" else "C.UTF-8",
                   "TUTORIAL_TMUX_SOCKET": "tutorial-" + secrets.token_hex(6)})
    if err := steps.managed_clash(sb.env, pass_env, settings):  # before any step
        raise Refusal(err)
    sb.env.update({name: os.environ[name] for name in pass_env} | settings)
    (sb.runner / "prelude.sh").write_text(PRELUDE.replace("RUNNER", str(sb.runner)))
    if sb.platform == "mac":
        (sb.runner / "sandbox.sb").write_text(PROFILE)
    return sb


def darwin_user_temp() -> str:
    """This user's Darwin temp dir, physical path; refuses anything but /private/var/folders/*/*/T."""
    r = subprocess.run(["/usr/bin/getconf", "DARWIN_USER_TEMP_DIR"], capture_output=True,
                       text=True, check=False)
    path = os.path.realpath(r.stdout.strip()) if r.returncode == 0 and r.stdout.strip() else ""
    if not re.fullmatch(r"/private/var/folders/[^/]+/[^/]+/T", path):
        raise Refusal(f"unexpected DARWIN_USER_TEMP_DIR: {path or r.stderr.strip()!r}")
    return path


def shell_argv(sb: Sandbox, *extra: str) -> list[str]:
    """bash, wrapped in sandbox-exec on macOS."""
    argv = ["/bin/bash", "--noprofile", "--norc", *extra]
    if sb.platform != "mac":
        return argv
    return ["/usr/bin/sandbox-exec", "-D", f"ROOT={sb.root}",
            "-D", f"USER_TEMP={darwin_user_temp()}",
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
        try:
            self._send(f". {sb.runner / 'prelude.sh'}\n")
            started = self._wait_done(30.0) == 0
        except (TimeoutError, BrokenPipeError):
            started = False
        if not started:
            self.close()
            log = (sb.runner / "shell.log").read_text(errors="replace")[-500:]
            raise Refusal(f"the sandboxed shell did not start: {log.strip()!r}")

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

    def run(self, block: Block, timeout: float) -> StepResult:
        """Run one step; its output stays in runner/step-N.out until redaction."""
        n = block.index
        script, out, envf = (self.sb.runner / f"step-{n}.{s}" for s in ("sh", "out", "env"))
        script.write_text(block.code)
        res = record(block, "pass")
        start = time.monotonic()
        try:
            fn = "__ts_step_declared" if block.expect_exit else "__ts_step"  # #13251
            self._send(f"{fn} {script} {out} {envf}\n")
            res.exit_code = self._wait_done(timeout)
            if res.exit_code is None:
                res.exit_code = self.proc.wait(timeout=10)
                res.note = "a command failed under set -e"
                if res.exit_code == 0:
                    res.status, res.note = "fail", "the step ended the shell (exit or exec)"
        except TimeoutError:
            self.kill()
            res.status, res.note = "timeout", f"timed out after {timeout:g}s"
        except BrokenPipeError:
            res.exit_code = self.proc.wait(timeout=10)
            res.note = "the shell had already exited"
            res.status = "fail"
        res.duration_s = round(time.monotonic() - start, 3)
        judge(res)
        return res

    def kill(self) -> None:
        """TERM the session's process group, wait up to 3s, then KILL it, always.

        The group outlives its leader: a background child that ignores TERM is
        still in it after the shell exits, so KILL never depends on the leader.
        """
        pgid = self.proc.pid  # start_new_session: the leader's pid is the group id
        try:
            os.killpg(pgid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        deadline = time.monotonic() + 3.0
        while time.monotonic() < deadline:
            self.proc.poll()  # reap the leader so a zombie does not hold the group
            try:
                os.killpg(pgid, 0)
            except ProcessLookupError:
                break
            time.sleep(0.05)
        try:
            os.killpg(pgid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass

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
    """Stop the root's tmux servers and stray holders; return a failure note each."""
    notes: list[str] = []
    tmux = shutil.which("tmux", path=sb.env["PATH"])
    for sock in sorted(Path(sb.env["TMUX_TMPDIR"]).glob("tmux-*/*")):
        if tmux and sock.is_socket():
            subprocess.run([tmux, "-S", str(sock), "kill-server"], env={"PATH": sb.env["PATH"]},
                           capture_output=True, timeout=10, check=False)
    if sb.platform == "mac":
        pids, error = steps.root_holders(sb.root)
        if error:
            notes.append(error)
        for pid in sorted(pids):
            notes.append(f"pid {pid} still held files under the root; sent TERM")
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
    return notes


def remove_root(root: Path) -> None:
    """Remove the recorded root by its literal path, after checking its shape."""
    if root.parent != sandbox_parent() or not root.name.startswith(ROOT_PREFIX):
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
    p.add_argument("--set-env", action="append", default=[], metavar="NAME=VALUE",
                   help="non-secret setting for the steps, e.g. TRUSTY_YES=1; never redacted "
                        "(secrets go through --pass-env)")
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
        if len(os.environ[name]) < MIN_SECRET_LEN:
            raise Refusal(f"--pass-env {name}: a value under {MIN_SECRET_LEN} characters "
                          "cannot be redacted safely")


def run(args: argparse.Namespace) -> int:
    try:
        blocks = parse_blocks(args.tutorial.read_text())
    except FenceError as exc:
        raise Refusal(f"{args.tutorial}: {exc}") from exc
    runnable = [b for b in blocks if b.platform in (None, args.platform) and not b.skip]
    if not runnable:
        raise Refusal(f"{args.tutorial}: no ```bash step to run on --platform "
                      f"{args.platform}; nothing would be checked")
    if args.plan:
        print("\n".join(plan_lines(blocks, args.platform)))
        return 0
    check_host(args)
    try:
        args.settings = parse_set_env(args.set_env, args.pass_env)
    except ValueError as exc:
        raise Refusal(str(exc)) from exc
    args.out.mkdir(parents=True, exist_ok=True)
    sb = make_sandbox(args.platform, args.pass_env, args.settings)
    try:
        return check_steps(args, blocks, len(runnable), sb)
    finally:
        if args.keep:
            print(f"kept root: {sb.root}", file=sys.stderr)
        else:
            try:
                remove_root(sb.root)
            except (OSError, Refusal) as exc:
                print(f"FAIL: could not remove root {sb.root}: {exc}", file=sys.stderr)


def check_steps(args: argparse.Namespace, blocks: list[Block], expected: int, sb: Sandbox) -> int:
    """Run the steps in sb, write the transcript, and print the verdict."""
    watch = default_watch() + (args.watch or []) if args.platform == "mac" else []
    before = snapshot(watch, real_home())
    results: list[StepResult] = []
    failed: StepResult | None = None
    secrets_seen = secret_values(sb.env)
    secrets_seen.update({sb.env[n]: n for n in args.pass_env})  # any name: redacted
    session = Session(sb)
    try:
        for b in blocks:
            base = record(b, "")
            if b.platform not in (None, args.platform):
                base.status = "skipped-platform"
            elif b.skip:
                base.status = "skipped-marker"  # #13251: run by hand, never here
            elif failed is not None:
                base.status = "not-run"
            else:
                base = session.run(b, args.step_timeout)
                secrets_seen.update(secret_values(read_envdump(sb.runner / f"step-{b.index}.env")))
                failed = base if base.status in ("fail", "timeout") else None
            results.append(base)
    finally:
        session.close()
    secrets_seen.update(secret_values(read_envdump(sb.runner / "env-exit")))
    version = tm_version(sb)
    leftovers = teardown(sb)
    changed = diff_snapshots(before, snapshot(watch, real_home())) if watch else []
    passed = sum(r.status == "pass" for r in results)
    ok = failed is None and not changed and not leftovers and passed == expected > 0
    summary = f"Checked on tm {version}, {os_label(args.platform)}"
    for r in results:
        r.command = redact(r.command, secrets_seen)
        if r.status in ("pass", "fail", "timeout"):
            r.output, r.output_truncated_bytes = step_output(
                sb.runner / f"step-{r.index}.out", secrets_seen, args.max_output)
    scrub_runner(sb.runner, secrets_seen)
    transcript = {
        "tutorial": str(args.tutorial), "platform": args.platform,
        "settings": args.settings,
        "summary": summary if ok else None, "result": "pass" if ok else "fail",
        "tm_version": version, "steps_expected": expected, "steps_passed": passed,
        "failed_step": None if failed is None else {"index": failed.index, "heading": failed.heading,
                                                    "exit_code": failed.exit_code},
        "host_check": {"watched": watch, "changed": changed[:200], "changed_count": len(changed)},
        "leftover_processes": leftovers, "root": str(sb.root), "root_kept": args.keep,
        "steps": [r.__dict__ for r in results],
    }
    transcript = home_relative(transcript, real_home())  # no account name in the file
    (args.out / "transcript.json").write_text(json.dumps(transcript, indent=2) + "\n")
    if failed is not None:
        how = failed.note if failed.status == "timeout" else f"exited {failed.exit_code}. {failed.note}"
        print(f"FAIL: step {failed.index} (line {failed.line}, '{failed.heading}') "
              f"{how}".rstrip(), file=sys.stderr)
    if changed:
        print(f"FAIL: {len(changed)} watched host path(s) changed, first: {changed[0]}",
              file=sys.stderr)
    for note in leftovers:
        print(f"FAIL: {note}", file=sys.stderr)
    if not ok:
        print(f"NOT CHECKED: {passed} of {expected} step(s) passed; no 'Checked on' line. "
              f"See {args.out / 'transcript.json'}", file=sys.stderr)
        return 1
    print(summary)
    return 0


def main(argv: list[str]) -> int:
    try:
        return run(parse_args(argv))
    except Refusal as exc:
        print(f"tutorial_sandbox: refused: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
