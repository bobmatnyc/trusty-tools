"""The private directory, environment and process rules of the live harness (#14053).

Why: the harness runs a real broker and a real Chromium on a desktop that also runs the owner's own. A default
path, an inherited variable or a login-Keychain read would reach the owner's.
What: [`Sandbox`] names every path the run uses, all inside one new directory. [`check`] refuses, before any
process starts, a path that resolves outside it, a socket path already in use, an environment that is not the
allowlist, a broker built or started without its test mode, and a browser that is not Chromium. [`Processes`]
finds and ends the processes this run started and no other. [`bounded`] and [`until`] name every wait.
Test: test_sandbox.py, which starts no broker and no browser.
"""

import contextlib
import hashlib
import json
import os
import secrets
import shutil
import signal
import subprocess
import tempfile
import time
from pathlib import Path

# Not TMPDIR: a macOS Unix socket path holds at most 103 bytes, and /private/var/folders/... uses half of them.
BASE = Path("/tmp").resolve()
SOCKET_PATH_MAX = 103
SOCKETS = ("service.sock", "agent.sock", "enrollment.sock", "operator.sock")
SEAMS = "TRUSTY_BROWSER_TEST_SEAMS"
# src/cli.rs TEST_SEAMS_BANNER, compiled only with the `test-seams` feature. A build without it ignores SEAMS and
# opens the login Keychain at the first pairing.
BANNER = "trusty-browser: TEST SEAMS ACTIVE (open enrollment check, in-memory keys)"
ALLOWED = {"PATH", "LANG", "HOME", "CFFIXED_USER_HOME", "TMPDIR"}
BIN_DIR = "TRUSTY_BROWSER_LIVE_BIN_DIR"
BUILD = "cargo build -p trusty-browser --bins --features test-seams"


class Refused(RuntimeError):
    """The harness will not start, or not continue; the message says what is missing or unsafe."""


class Sandbox:
    """One new 0700 directory and every path of the run inside it."""

    def __init__(self):
        self.root = Path(tempfile.mkdtemp(prefix="tb-live-", dir=BASE))
        self.bin = self.root / "bin"
        self.state = self.root / "state"
        self.home = self.root / "home"
        self.tmp = self.root / "tmp"
        self.profile = self.root / "profile"
        self.hosts = self.profile / "NativeMessagingHosts"
        self.logs = self.root / "logs"
        self.extension = self.root / "extension"  # made later, from what the broker publishes
        for made in (self.bin, self.state, self.home, self.tmp, self.profile, self.hosts, self.logs):
            made.mkdir(mode=0o700)
        self.browser_bin, self.mcp_bin = self.bin / "trusty-browser", self.bin / "trusty-browser-mcp"
        # A name no installed manifest can hold, so a wrong manifest lookup fails instead of finding the owner's.
        self.hashes = {}  # {binary name: sha256}, filled by install_binaries
        self.host_name = f"com.trusty.browser.live_{secrets.token_hex(8)}"

    def paths(self):
        return [self.bin, self.browser_bin, self.mcp_bin, self.state, self.home, self.tmp, self.profile, self.hosts,
                self.logs, self.extension, *self.sockets()]

    def sockets(self):
        return [self.state / name for name in SOCKETS]

    def environment(self, **extra):
        """The whole environment of a child process; nothing is inherited."""
        # CFFIXED_USER_HOME is what macOS frameworks read for the home directory; they do not read HOME first.
        return {"PATH": "/usr/bin:/bin", "LANG": "en_US.UTF-8", "HOME": str(self.home),
                "CFFIXED_USER_HOME": str(self.home), "TMPDIR": str(self.tmp), **extra}

    def broker_environment(self):
        return self.environment(**{SEAMS: "1"})

    def install_binaries(self):
        """Copy the two built binaries in, so what is checked is what runs, whatever a later build replaces.

        Their hashes are recorded because the binaries report a crate version but no commit, so a build of other
        Rust sources at the same version cannot be refused here. stack.py `copy_extension` refuses a broker that
        embeds another extension than this checkout's.
        """
        given = os.environ.get(BIN_DIR)
        if not given:
            raise Refused(f"{BIN_DIR} is not set: name the directory that holds the output of `{BUILD}`")
        for target in (self.browser_bin, self.mcp_bin):
            source = Path(given) / target.name
            if not source.is_file():
                raise Refused(f"{source} is missing: run `{BUILD}` and set {BIN_DIR} to its output directory")
            shutil.copy2(source, target)
            self.hashes[target.name] = hashlib.sha256(target.read_bytes()).hexdigest()

    def remove(self):
        shutil.rmtree(self.root)


def chromium():
    """The Chromium this Playwright release names, or TRUSTY_CHROMIUM. Only looks; starts and installs nothing."""
    try:
        import playwright
    except ImportError as missing:
        raise Refused("Playwright is missing: run `python3 -m pip install playwright pytest`") from missing
    if os.environ.get("TRUSTY_CHROMIUM"):
        return Path(os.environ["TRUSTY_CHROMIUM"])
    listed = json.loads((Path(playwright.__file__).parent / "driver/package/browsers.json").read_text())
    [revision] = [b["revision"] for b in listed["browsers"] if b["name"] == "chromium"]
    cache = Path(os.environ.get("PLAYWRIGHT_BROWSERS_PATH") or Path.home() / "Library/Caches/ms-playwright")
    name = "Google Chrome for Testing"
    for cpu in ("arm64", "x64"):
        found = cache / f"chromium-{revision}" / f"chrome-mac-{cpu}" / f"{name}.app/Contents/MacOS/{name}"
        if found.is_file():
            return found
    raise Refused(f"no Chromium {revision} in {cache}: run `python3 -m playwright install chromium`"
                  " or set TRUSTY_CHROMIUM")


def check(box, broker_env, browser):
    """Raise [`Refused`] unless this run can touch nothing outside `box`. Runs before the first process."""
    root = box.root
    info = root.lstat()
    if root.resolve() != root or root.parent != BASE or info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise Refused(f"{root} is not a private directory made for this run")
    for path in box.paths():
        if not path.resolve().is_relative_to(root):
            raise Refused(f"{path} resolves to {path.resolve()}, outside {root}")
    for sock in box.sockets():
        if os.path.lexists(sock):
            raise Refused(f"{sock} already exists: it may belong to a running service")
        if len(os.fsencode(sock)) > SOCKET_PATH_MAX:
            raise Refused(f"{sock} is longer than a Unix socket path may be")
    if broker_env.get(SEAMS) != "1":
        raise Refused(f"test mode is off: {SEAMS} must be 1 for the broker")
    for env in (box.environment(), broker_env):
        if set(env) - {SEAMS} != ALLOWED:
            raise Refused(f"the environment is not the allowlist: {sorted(set(env) ^ ALLOWED)}")
        for name in ("HOME", "CFFIXED_USER_HOME", "TMPDIR"):
            if not Path(env[name]).resolve().is_relative_to(root):
                raise Refused(f"{name} is {env[name]}, outside {root}")
    if BANNER.encode() not in box.browser_bin.read_bytes():
        raise Refused(f"{box.browser_bin.name} was built without its test mode and would open the login Keychain:"
                      f" run `{BUILD}`")
    real = browser.resolve()
    if not real.is_file() or real.name not in ("Google Chrome for Testing", "Chromium"):
        raise Refused(f"{real} is not a Chromium or Chrome for Testing executable")


# --- waits -----------------------------------------------------------------------------------------------------

def until(what, seconds, probe, gone=lambda: None):
    """`probe()`'s first true value; `gone()` answers a reason to stop early, such as an exited process."""
    limit = time.monotonic() + seconds
    while True:
        found = probe()
        if found:
            return found
        reason = gone()
        if reason:
            raise Refused(f"waiting for {what}: {reason}")
        if time.monotonic() >= limit:
            raise TimeoutError(f"waited {seconds} s for {what}")
        time.sleep(0.05)


@contextlib.contextmanager
def bounded(what, seconds):
    """Bound a call that has no timeout of its own (Playwright start and close). Main thread only; do not nest."""
    def expire(_signum, _frame):
        raise TimeoutError(f"waited {seconds} s for {what}")
    before = signal.signal(signal.SIGALRM, expire)
    signal.setitimer(signal.ITIMER_REAL, seconds)
    try:
        yield
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, before)


# --- processes -------------------------------------------------------------------------------------------------

def table():
    """Every live process as {(pid, start time): (parent pid, command)}; the pair survives a reused pid."""
    out = subprocess.run(["/bin/ps", "-ww", "-axo", "pid=,ppid=,stat=,lstart=,command="], capture_output=True,
                         text=True, errors="replace", check=True, timeout=10, env={"LC_ALL": "C"}).stdout
    rows = {}
    for line in out.splitlines():
        part = line.split(None, 8)
        if len(part) == 9 and not part[2].startswith("Z"):
            rows[int(part[0]), " ".join(part[3:8])] = (int(part[1]), part[8])
    return rows


class Processes:
    """The processes started since this object was made: this process's new descendants, and any that were
    re-parented to pid 1 and run an executable of this run with the run's directory in their command line."""

    def __init__(self, box, browser):
        self.root = str(box.root)
        # Chromium's helpers sit in the same .app bundle as its main executable.
        self.executables = (str(box.bin) + "/", str(browser.resolve().parents[1]) + "/")
        self.before = set(table())
        self.seen = set()

    def note(self):
        """Add the processes running now to the known ones, and return the known ones still running."""
        rows = table()
        fresh = {key: row for key, row in rows.items() if key not in self.before}
        family, grew = {os.getpid()}, True
        while grew:
            children = {pid for (pid, _), (parent, _) in fresh.items() if parent in family} - family
            family |= children
            grew = bool(children)
        for key, (parent, command) in fresh.items():
            orphan = parent == 1 and command.startswith(self.executables) and self.root in command
            if orphan or (key[0] in family and not command.startswith("/bin/ps ")):
                self.seen.add(key)
        return {key: rows[key][1] for key in self.seen if key in rows}

    def end(self):
        """End what is still running, politely first; the commands that needed a signal."""
        with contextlib.suppress(TimeoutError):
            until("the started processes to exit", 10, lambda: not self.note())
        left = self.note()
        for sign in (signal.SIGTERM, signal.SIGKILL):
            for pid, _ in self.note():
                with contextlib.suppress(ProcessLookupError):
                    os.kill(pid, sign)
            with contextlib.suppress(TimeoutError):
                until(f"the started processes to end after {sign.name}", 5, lambda: not self.note())
        still = self.note()
        if still:
            raise RuntimeError(f"processes of this run would not end: {still}")
        return sorted(left.values())
