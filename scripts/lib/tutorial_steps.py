"""tutorial_steps.py — the parts of scripts/tutorial_sandbox.py that run no step.

Why: keeps the runner under the 500-SLOC cap; nothing here starts the session
  or the sandbox, so the selftest can drive these functions directly.
What: the tutorial fence parser (parse_blocks, which rejects a fence it cannot
  classify and reads its tutorial-exit, tutorial-skip or tutorial-setup comment), the --plan
  lines (plan_lines), the step verdict (judge),
  secret redaction (secret_values, redact) and the redact-then-
  truncate step output reader (step_output), the --keep scrub of the
  runner's files (scrub_runner), the macOS sandbox profile (PROFILE), the
  session prelude (PRELUDE), the --set-env parser (parse_set_env), the
  env-dump reader, the host
  snapshot and diff used by the macOS host check, the OS label, the lsof
  check for processes still holding files under the root (root_holders) and
  the daemon socket-path budget for the sandbox HOME (socket_budget_error) and
  the 0700, own-user check of the sandbox parent (private_dir), and the refusal
  of a --pass-env/--set-env NAME the sandbox sets itself (managed_clash).
Test: scripts/tutorial_sandbox_selftest.sh
"""

from __future__ import annotations

import glob
import os
import platform as pyplatform
import re
import stat
import subprocess
from dataclasses import dataclass
from pathlib import Path

SECRET_NAME = re.compile(r"TOKEN|SECRET|KEY|PASSWORD", re.IGNORECASE)
MIN_SECRET_LEN = 4

# The session prelude. __ts_step sources one step file under set -e: a failing
# command ends the shell with its status, which the runner reads as the step's
# exit code. A step that turns set -e off still reports its last status.
# __ts_step_declared runs a step that declares its exit (#13251) in the same
# shell with set -e off, so a non-zero exit ends neither the step nor the
# session; its status is the last command's, and its shell state carries.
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
__ts_step_declared() {
  set +e
  . "$1" >"$2" 2>&1 </dev/null
  __ts_rc=$?
  __ts_envdump "$3"
  printf '__TS_DONE__ %s\\n' "$__ts_rc"
}
trap '__ts_envdump "RUNNER/env-exit"' EXIT
printf '__TS_DONE__ 0\\n'
"""

# CommonMark: an opening fence is indented 0-3 spaces; 4+ is an indented code
# block at the margin, but a fence inside a list item (rendered as code).
FENCE_OPEN = re.compile(r"^( {0,3})(`{3,}|~{3,})(.*)$")
BASH_LIKE = re.compile(r"^\s*(`{3,}|~{3,})\s*bash", re.IGNORECASE)
PLATFORM_MARKERS = {"On macOS:": "mac", "On Linux:": "linux"}
# #13251: `<!-- tutorial-exit: 1 -->` (or `0,1`) directly above a ```bash fence.
EXPECT_EXIT = re.compile(r"^\s*<!--\s*tutorial-exit\b(.*)$")
EXPECT_BODY = re.compile(r":\s*(\d{1,3}(?:\s*,\s*\d{1,3})*)\s*-->\s*$")
# #13251: `<!-- tutorial-skip: <reason> -->`, placed as tutorial-exit is: a step run by hand;
# `<!-- tutorial-setup: <reason> -->`: a sandbox stand-in that runs and the site never shows.
REASON_MARK = re.compile(r"^\s*<!--\s*tutorial-(skip|setup)\b(.*)$")
SKIP_BODY = re.compile(r":\s*((?:(?!-->).)*?\S)\s*-->\s*$")
LSOF = "/usr/sbin/lsof"
LSOF_TIMEOUT = 120.0

# The macOS sandbox-exec profile; the runner passes ROOT, USER_TEMP and KEYCHAINS.
PROFILE = """(version 1)
(allow default)
(deny file-write*)
(allow file-write* (subpath (param "ROOT")) (subpath "/dev"))
; USER_TEMP is this user's Darwin temp dir (getconf DARWIN_USER_TEMP_DIR),
; the one .../T folder, not /var/folders. macOS mktemp writes there and
; reads TMPDIR only as a fallback, so the install.sh mktemp calls fail
; without it.
(allow file-write* (subpath (param "USER_TEMP")))
(deny file-read* (subpath (param "KEYCHAINS")) (regex #"/\\.env\\.local$"))
; securityd and secd read the keychain files for their caller, so the file
; deny above does not keep a step out of the Keychain on its own.
(deny mach-lookup (global-name "com.apple.SecurityServer")
                  (global-name "com.apple.securityd.xpc"))
; launchd refuses to create a job for a client whose sandbox denies this,
; whatever binary asks; the exec deny stops /bin/launchctl itself.
(deny job-creation)
(deny process-exec (literal "/bin/launchctl"))
"""


class FenceError(ValueError):
    """A ```bash-like fence the runner cannot run as written: never skipped silently."""


@dataclass
class Block:
    """One ```bash fence: 1-based line, heading, platform, declared exits, skip and setup reasons."""

    index: int
    line: int
    heading: str
    platform: str | None
    code: str
    expect_exit: tuple[int, ...] | None = None
    skip: str | None = None
    setup: str | None = None


@dataclass
class StepResult:
    """One step's transcript record; exit_code is the actual exit, None on a timeout.

    kind is "setup" for a tutorial-setup stand-in (#13251), else "step".
    """

    index: int
    line: int
    heading: str
    platform: str | None
    status: str
    command: str
    expected_exit: list[int] | None = None
    exit_code: int | None = None
    duration_s: float | None = None
    output: str = ""
    output_truncated_bytes: int = 0
    note: str = ""
    skip_reason: str | None = None
    kind: str = "step"
    setup_reason: str | None = None


def record(b: Block, status: str) -> StepResult:
    """A step's transcript record, before it runs."""
    expect = list(b.expect_exit) if b.expect_exit else None
    return StepResult(b.index, b.line, b.heading, b.platform, status, b.code, expect,
                      skip_reason=b.skip, kind="setup" if b.setup else "step",
                      setup_reason=b.setup)


def plan_lines(blocks: list[Block], platform: str) -> list[str]:
    """One --plan line per fence: run, setup (runs; with its reason), or skip (other platform,
    or with its tutorial-skip reason).

    Test: tutorial_sandbox_selftest.sh `plan-linux`, `plan-expect-exit`, `plan-skip`, `plan-setup`.
    """
    out = []
    for b in blocks:
        runs = b.platform in (None, platform) and not b.skip
        verdict = ("setup" if b.setup else "run") if runs else "skip"
        what = (f"skipped ({b.skip})" if b.skip
                else "exit " + ",".join(map(str, b.expect_exit or (0,)))
                + (f" ({b.setup})" if b.setup else ""))
        out.append(f"{verdict} step {b.index} line {b.line} [{b.platform or 'all'}] "
                   f"{what} {b.heading}")
    return out


def judge(res: StepResult) -> None:
    """Fail a "pass" step whose exit is not its declared exit (0 when undeclared).

    A "timeout" or an already-"fail" step is left as it is.
    Test: tutorial_sandbox_selftest.sh `expect-exit-match`, `expect-exit-mismatch`.
    """
    allowed = res.expected_exit or [0]
    if res.status == "pass" and res.exit_code not in allowed:
        res.status = "fail"
        if res.expected_exit:
            res.note = (f"expected exit {','.join(map(str, allowed))}, "
                        f"got {res.exit_code}")


def parse_expect(line: str, lineno: int) -> tuple[int, ...] | None:
    """The exit codes a `<!-- tutorial-exit: N[,N] -->` line declares; None for other lines.

    Raises FenceError for a malformed declaration or a code above 255.
    """
    if not (m := EXPECT_EXIT.match(line)):
        return None
    body = EXPECT_BODY.fullmatch(m.group(1))
    codes = tuple(int(c) for c in body.group(1).split(",")) if body else ()
    if not codes or max(codes) > 255:
        raise FenceError(f"line {lineno}: expected '<!-- tutorial-exit: N -->' or "
                         f"'<!-- tutorial-exit: N,M -->' with N in 0-255, got {line.strip()!r}")
    return codes


def parse_marker(line: str, lineno: int) -> tuple[str, object] | None:
    """("exit", codes), ("skip", reason) or ("setup", reason) for a runner marker line.

    None for any other line. Raises FenceError for a malformed marker: a bad
    tutorial-exit, or a tutorial-skip or tutorial-setup with no reason.
    """
    if (codes := parse_expect(line, lineno)) is not None:
        return "exit", codes
    if not (m := REASON_MARK.match(line)):
        return None
    if not (body := SKIP_BODY.fullmatch(m.group(2))):
        raise FenceError(f"line {lineno}: expected '<!-- tutorial-{m.group(1)}: <reason> -->' "
                         f"with a non-empty reason, got {line.strip()!r}")
    return m.group(1), body.group(1)


def orphan(mark: tuple[int, str, object]) -> FenceError:
    """The error for a runner marker comment that no ```bash fence follows."""
    return FenceError(f"line {mark[0]}: a tutorial-{mark[1]} comment not directly above "
                      "a ```bash fence")


def parse_blocks(text: str) -> list[Block]:
    """Return every ```bash fence in document order, with heading and platform.

    Front matter, other fence languages and fences nested in a longer fence are
    skipped. An opening fence indented 1-3 spaces is a fence; up to that many
    spaces are removed from each body line, as CommonMark does. Raises
    FenceError for a fence whose info string starts with `bash` but is not
    exactly `bash` (```bash{1}, ```bash title=x) and for a ```bash fence
    indented 4+ columns. The platform is set when the last non-blank line
    before the fence is exactly a PLATFORM_MARKERS key. A tutorial-exit,
    tutorial-skip or tutorial-setup comment (parse_marker) applies to the next
    ```bash fence; any other non-blank line or fence after it first is a
    FenceError, so a marker is never dropped. A fence may carry tutorial-exit and
    tutorial-setup together (a stand-in that declares its exit). tutorial-skip
    with either other marker is a FenceError (refused_pair): a skipped step never
    runs, so it has no exit to declare and cannot stand in for anything.
    """
    lines = text.splitlines()
    i, blocks, heading, prev, marks = 0, [], "", "", {}
    if lines and lines[0].strip() == "---":
        i = next((k + 1 for k in range(1, len(lines)) if lines[k].strip() == "---"), 0)
    while i < len(lines):
        line = lines[i]
        if (found := parse_marker(line, i + 1)) is not None:
            if found[0] in marks:
                raise orphan(marks[found[0]])
            if err := refused_pair(set(marks) | {found[0]}, i + 1):
                raise err
            marks[found[0]], i = (i + 1, *found), i + 1
            continue
        m = FENCE_OPEN.match(line)
        if m and m.group(2)[0] == "`" and "`" in m.group(3):
            m = None  # a backtick fence's info string cannot hold a backtick
        if not m:
            if BASH_LIKE.match(line):
                raise FenceError(f"line {i + 1}: a ```bash fence indented 4+ columns (or by a "
                                 "tab) cannot be classified; indent it 0-3 spaces")
            if marks and line.strip():
                raise orphan(min(marks.values()))
            if line.startswith("## "):
                heading = line[3:].strip()
            if line.strip():
                prev = line.strip()
            i += 1
            continue
        indent, fence, info = len(m.group(1)), m.group(2), m.group(3).strip()
        lang, start = info.lower(), i + 1
        if lang.startswith("bash") and lang != "bash":
            raise FenceError(f"line {start}: fence info string {info!r} is not exactly 'bash'; "
                             "the runner runs only ```bash fences")
        if marks and lang != "bash":
            raise orphan(min(marks.values()))
        close = re.compile(r"^ {0,3}" + re.escape(fence[0]) + "{" + str(len(fence)) + r",}\s*$")
        dedent = re.compile(r"^ {0,%d}" % indent)
        i += 1
        body = []
        while i < len(lines) and not close.match(lines[i]):
            body.append(dedent.sub("", lines[i], count=1))
            i += 1
        i += 1
        if lang == "bash":
            val = {k: m[2] for k, m in marks.items()}
            blocks.append(Block(len(blocks) + 1, start, heading, PLATFORM_MARKERS.get(prev),
                                "\n".join(body) + "\n", val.get("exit"), val.get("skip"),
                                val.get("setup")))
        prev, marks = "", {}
    if marks:
        raise orphan(min(marks.values()))
    return blocks


def refused_pair(kinds: set[str], lineno: int) -> FenceError | None:
    """The error for tutorial-skip combined with tutorial-exit or tutorial-setup; else None.

    Test: tutorial_sandbox_selftest.sh `skip-exit-both-refused`, `setup-skip-refused`.
    """
    if "skip" not in kinds or len(kinds) == 1:
        return None
    other = "exit" if "exit" in kinds else "setup"
    why = ("a skipped step never runs, so keep only tutorial-skip" if other == "exit"
           else "a setup step runs and a skipped step never does; keep one")
    return FenceError(f"line {lineno}: a fence carries both tutorial-{other} and "
                      f"tutorial-skip; {why}")


def secret_values(env: dict[str, str]) -> dict[str, str]:
    """Map value -> name for every secret-named variable worth redacting."""
    return {v: k for k, v in env.items() if SECRET_NAME.search(k) and len(v) >= MIN_SECRET_LEN}


def redact(text: str, values: dict[str, str]) -> str:
    """Replace every secret value (longest first) with [REDACTED:<name>]."""
    for value in sorted(values, key=len, reverse=True):
        text = text.replace(value, f"[REDACTED:{values[value]}]")
    return text


def home_relative(obj, home: Path):
    """Return obj (nested dict/list/str) with each path under home written as ~/...

    Both the given and the physical spelling of home are rewritten, so the
    account name never reaches a transcript. A longer sibling name (home "ab" for
    home "a") is left alone.
    """
    spellings = {str(home), os.path.realpath(home)} - {"", "/"}
    pat = re.compile("|".join(re.escape(h) for h in sorted(spellings, key=len, reverse=True))
                     + r"(?![\w.-])") if spellings else None

    def walk(x):
        if isinstance(x, str):
            return pat.sub("~", x) if pat else x
        if isinstance(x, list):
            return [walk(i) for i in x]
        if isinstance(x, dict):
            return {k: walk(v) for k, v in x.items()}
        return x

    return walk(obj)


def step_output(path: Path, values: dict[str, str], limit: int) -> tuple[str, int]:
    """Return (text, bytes dropped): the file redacted in full, THEN cut to head and tail.

    Redacting first means a cut can never leave part of a secret behind.
    """
    try:
        text = redact(path.read_bytes().decode("utf-8", "replace"), values)
    except FileNotFoundError:
        return "", 0
    data = text.encode("utf-8")
    if len(data) <= limit:
        return text, 0
    half = limit // 2
    dropped = len(data) - 2 * half
    return (data[:half].decode("utf-8", "replace")
            + f"\n[... {dropped} bytes truncated ...]\n"
            + data[-half:].decode("utf-8", "replace")), dropped


def scrub_runner(runner: Path, values: dict[str, str]) -> None:
    """Delete the env dumps and rewrite step output and shell.log redacted (for --keep)."""
    for f in runner.glob("step-*.env"):
        f.unlink()
    (runner / "env-exit").unlink(missing_ok=True)
    for f in [*runner.glob("step-*.out"), runner / "shell.log"]:
        if f.exists():
            f.write_text(redact(f.read_bytes().decode("utf-8", "replace"), values))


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


# sockaddr_un.sun_path bytes, NUL included (trusty-common uds::sun_path_capacity).
SUN_PATH = {"mac": 104, "linux": 108}
SOCKET_MARGIN = 8
# The data dir under HOME (dirs::data_dir; the session sets XDG_DATA_HOME on Linux).
DATA_DIR = {"mac": "Library/Application Support", "linux": ".local/share"}
# Daemons that bind trusty_common::daemon_socket_path: <data>/<app>/<app>.sock.
SOCKET_APPS = ("trusty-analyze", "trusty-console", "trusty-events", "trusty-memory",
               "trusty-search", "trusty-mpm")
# Sockets at a fixed place under HOME (trusty-secrets SOCKET_SUBPATH, trusty-browser state).
# HOME-relative names, joined to the sandbox HOME only to measure socket-path length.
HOME_SOCKETS = (".trusty-tools/trusty-secrets/secrets.sock",  # path-literal: allow (length only)
                ".trusty/browser/enrollment.sock")


def longest_socket(home: str, platform: str) -> str:
    """The longest known daemon socket path under `home`; the first listed wins a tie."""
    data = f"{home}/{DATA_DIR[platform]}"
    paths = [f"{data}/{a}/{a}.sock" for a in SOCKET_APPS] + [f"{home}/{p}" for p in HOME_SOCKETS]
    return max(paths, key=lambda p: len(os.fsencode(p)))


def socket_budget_error(home: str, platform: str) -> str | None:
    """None when every known socket under `home` fits sun_path with SOCKET_MARGIN to spare.

    Else one line naming the longest socket path, its byte count and the budget:
    sun_path less the NUL less the margin (95 bytes on macOS, 99 on Linux).
    """
    path = longest_socket(home, platform)
    size, cap = len(os.fsencode(path)), SUN_PATH[platform]
    budget = cap - 1 - SOCKET_MARGIN
    if size <= budget:
        return None
    label = "macOS" if platform == "mac" else "Linux"
    return (f"sandbox HOME is too long for a daemon socket: {path} is {size} bytes, over the "
            f"{budget}-byte budget ({cap}-byte {label} sun_path, less the NUL and an "
            f"{SOCKET_MARGIN}-byte margin)")


def private_dir(path: Path) -> str | None:
    """Make `path` a 0700 directory this user owns; else one line saying why not.

    On macOS the parent is /Users/Shared/.tsb, in a folder every local user
    can write. lstat, not stat: a symlink planted there is refused, never followed.
    """
    try:
        path.mkdir(mode=0o700)
    except FileExistsError:
        pass
    except OSError as exc:
        return f"cannot create the sandbox parent {path}: {exc}"
    try:
        st = os.lstat(path)
        if not stat.S_ISDIR(st.st_mode):
            return f"the sandbox parent {path} is not a directory (a symlink or file); remove it"
        if st.st_uid != os.getuid():
            return (f"the sandbox parent {path} is owned by uid {st.st_uid}, not this user "
                    f"(uid {os.getuid()}); another user's folder is never used")
        os.chmod(path, 0o700)
    except OSError as exc:
        return f"cannot use the sandbox parent {path}: {exc}"
    return None


def managed_clash(managed: dict[str, str], pass_env: list[str],
                  settings: dict[str, str]) -> str | None:
    """None, or one line naming each --pass-env/--set-env NAME already in `managed`.

    `managed` is the environment the sandbox built for itself, so the refused set
    follows populate() and cannot drift: an override would move HOME off the
    checked socket budget or hide tmux servers from teardown.
    """
    clash = sorted((set(pass_env) | set(settings)) & set(managed))
    if not clash:
        return None
    return (f"--pass-env/--set-env {', '.join(clash)}: the sandbox sets "
            f"{'this' if len(clash) == 1 else 'these'} itself; it cannot be overridden")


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


def root_holders(root: Path) -> tuple[set[int], str | None]:
    """Return (pids holding files under root, None) or (pids, why lsof could not answer).

    lsof exits 1 both when nothing holds a file and on an error; an error is
    told apart by a stderr line that is not a WARNING. A missing lsof, a
    timeout or any other error is returned as text so the caller fails closed.
    """
    try:
        r = subprocess.run([LSOF, "-t", "+D", str(root)], capture_output=True, text=True,
                           timeout=LSOF_TIMEOUT, check=False)
    except (OSError, subprocess.TimeoutExpired) as exc:
        return set(), f"lsof could not check the root: {exc}"
    pids = {int(p) for p in r.stdout.split() if p.isdigit()} - {os.getpid()}
    errors = [ln for ln in r.stderr.splitlines() if ln.strip() and "WARNING" not in ln]
    if r.returncode not in (0, 1) or errors:
        return pids, f"lsof exited {r.returncode}: {'; '.join(errors)[:300]}"
    return pids, None


def parse_set_env(items: list[str], pass_env: list[str]) -> dict[str, str]:
    """Return the --set-env NAME=VALUE items as a dict, or raise ValueError on the first bad one."""
    settings: dict[str, str] = {}
    for arg in items:
        name, eq, value = arg.partition("=")
        if not eq or not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name):
            raise ValueError(f"--set-env {arg!r}: expected NAME=VALUE with a valid NAME")
        if name in pass_env:
            raise ValueError(f"--set-env {name}: also named by --pass-env; use one or the other")
        if SECRET_NAME.search(name):
            raise ValueError(f"--set-env {name}: a secret-shaped name (TOKEN|SECRET|KEY|PASSWORD) "
                             "is never echoed or redacted here; pass it with --pass-env")
        if "\0" in value:
            raise ValueError(f"--set-env {name}: a value cannot hold a NUL byte")
        settings[name] = value
    return settings
