"""Decision tests of scripts/ta-mac-autobuild.sh (#14911).

Why: the script decides on its own, every 600 s, whether to build and install
the Mac app; a wrong decision rebuilds in a loop, spams notices or replaces the
app while it runs.
What: each test runs the real script against a temporary origin (a bare git
repository) and its clone, with fakes for everything else: a committed fake
build-app.sh, a fake install-ta-mac-app.sh, and fake `sysctl`, `tm` and inbox
commands on PATH. No Swift build, no signing, no install, no network.
Run: python3 -B -m unittest discover -v -s scripts/tests -p 'test_ta_mac_autobuild.py'
"""
from __future__ import annotations

import fcntl
import os
import plistlib
import re
import shutil
import signal
import subprocess
import time
import tempfile
import textwrap
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "ta-mac-autobuild.sh"

FAKE_BUILD = """\
#!/bin/sh
# Fake build-app.sh: records the commit it builds, then makes an app or fails.
cd "$(dirname "$0")/.." || exit 9
git rev-parse HEAD >> "$FAKE_DIR/builds"
if [ -n "${FAKE_BUILD_HANG:-}" ]; then
  sleep 300 &
  echo "$!" >> "$FAKE_DIR/children"
  wait
fi
[ "${FAKE_BUILD_RC:-0}" = 0 ] || exit "$FAKE_BUILD_RC"
mkdir -p "Trusty Assistants.app/Contents"
git rev-parse HEAD > "Trusty Assistants.app/Contents/commit"
"""

FAKE_INSTALL = """\
#!/bin/sh
# Fake install-ta-mac-app.sh: --source APP; the mode picks the outcome.
cat "$2/Contents/commit" >> "$FAKE_DIR/installs"
case "${FAKE_INSTALL:-ok}" in
  ok) echo "INSTALLED: /Applications/Trusty Native.app"; exit 0 ;;
  running) echo "REFUSED: the app is running (process 42)." >&2; exit 1 ;;
  cleanup) echo "IN PLACE: the new app" >&2; exit 3 ;;
  ci) echo 'REFUSED: CI of commit x is not green: "Test" is in_progress/none.' >&2; exit 1 ;;
  *) echo "REFUSED: the bundle id differs: installed a, new b." >&2; exit 1 ;;
esac
"""

FAKE_SYSCTL = """\
#!/bin/sh
echo "{ 1.00 2.00 ${FAKE_LOAD15:-3.00} }"
"""

FAKE_TM = """\
#!/bin/sh
if [ "${FAKE_LEASE:-free}" = busy ]; then held=12; else held=0; fi
echo "tm build-lease census on fake: 0 build group(s) without a lease, $held lease(s) held, ceiling 12"
if [ "${FAKE_LEASE:-free}" = unusable ]; then echo "  lease store unusable: permission denied"; fi
"""

# A git that hangs in `fetch` when FAKE_FETCH_HANG is set, else the real git.
FAKE_GIT = """\
#!/bin/sh
if [ -n "${FAKE_FETCH_HANG:-}" ] && [ "$3" = fetch ]; then
  sleep 300 &
  echo "$!" >> "$FAKE_DIR/children"
  wait
  exit 1
fi
exec "$REAL_GIT" "$@"
"""

FAKE_NOTIFY = """\
#!/bin/sh
[ "${FAKE_NOTIFY_RC:-0}" = 0 ] || exit "$FAKE_NOTIFY_RC"
printf '%s\\n' "$*" >> "$FAKE_DIR/notices"
"""


def write_exe(path: Path, body: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body)
    path.chmod(0o755)


class AutobuildTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        root = Path(self._tmp.name)
        self.fake = root / "fake"
        self.state = root / "state"
        self.origin = root / "origin.git"
        self.dev = root / "dev"
        self.repo = root / "repo"
        bindir = self.fake / "bin"
        write_exe(bindir / "sysctl", FAKE_SYSCTL)
        write_exe(bindir / "tm", FAKE_TM)
        write_exe(bindir / "notify-bin", FAKE_NOTIFY)
        write_exe(bindir / "git", FAKE_GIT)
        home = root / "home"
        home.mkdir()
        self.env = {
            "PATH": f"{bindir}{os.pathsep}{os.environ['PATH']}",
            "HOME": str(home),
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "dev@example.com",
            "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "dev@example.com",
            "FAKE_DIR": str(self.fake),
            "REAL_GIT": shutil.which("git") or "git",
            "TA_AUTOBUILD_REPO": str(self.repo),
            "TA_AUTOBUILD_TEST_ONLY_STATE_DIR": str(self.state),
            "ARCHITECT_INBOX_BIN": str(bindir / "notify-bin"),
            "TM_BIN": str(bindir / "tm"),
        }
        self.git("init", "--quiet", "--bare", "--initial-branch=main", str(self.origin))
        self.git("clone", "--quiet", str(self.origin), str(self.dev))
        write_exe(self.dev / "assistants-app-native/NativeSession/build-app.sh", FAKE_BUILD)
        (self.dev / "assistants-app-native/Config").mkdir()
        (self.dev / "assistants-app-native/Config/Shared.xcconfig").write_text("A = 1\n")
        self.commit("app: first", "README.md", "x\n")
        self.git("clone", "--quiet", str(self.origin), str(self.repo))
        write_exe(self.repo / "scripts/install-ta-mac-app.sh", FAKE_INSTALL)

    def tearDown(self) -> None:
        for pid in self.lines("children"):
            try:
                os.kill(int(pid), signal.SIGKILL)
            except (ProcessLookupError, ValueError):
                pass
        self._tmp.cleanup()

    # ---- helpers --------------------------------------------------------

    def git(self, *args: str, cwd: Path | None = None) -> str:
        return subprocess.run(["git", *args], cwd=cwd, env=self.env, check=True,
                              capture_output=True, text=True).stdout.strip()

    def commit(self, message: str, path: str, text: str) -> str:
        """Write one file in the dev clone, commit every change, push to origin main."""
        target = self.dev / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)
        self.git("add", "--all", cwd=self.dev)
        self.git("commit", "--quiet", "-m", message, cwd=self.dev)
        self.git("push", "--quiet", "origin", "HEAD:main", cwd=self.dev)
        return self.git("rev-parse", "HEAD", cwd=self.dev)

    def app_change(self, n: int) -> str:
        return self.commit(f"app change {n}", f"assistants-app-native/Sources/f{n}.swift", f"{n}\n")

    def run_script(self, timeout: int = 60, **env: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(["/bin/bash", str(SCRIPT)], env={**self.env, **env},
                              capture_output=True, text=True, timeout=timeout)

    def assert_children_gone(self) -> None:
        pids = [int(pid) for pid in self.lines("children")]
        self.assertTrue(pids, "the fake step started no child")
        for pid in pids:
            for _ in range(50):
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    break
                time.sleep(0.1)
            else:
                self.fail(f"child {pid} of the timed-out step is still alive")

    def lines(self, name: str) -> list[str]:
        path = self.fake / name
        return path.read_text().splitlines() if path.exists() else []

    def stamp(self) -> list[str]:
        return (self.state / "stamp").read_text().split()

    def baseline(self) -> str:
        first = self.run_script()
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        return self.stamp()[0]

    def assert_no_worktrees(self) -> None:
        self.assertEqual(list((self.state / "work").iterdir()), [])
        listed = self.git("worktree", "list", "--porcelain", cwd=self.repo)
        self.assertEqual(listed.count("worktree "), 1, listed)

    # ---- cases ----------------------------------------------------------

    def test_first_run_records_origin_main_without_a_build(self) -> None:
        head = self.git("rev-parse", "HEAD", cwd=self.dev)
        self.assertEqual(self.baseline(), head)
        self.assertEqual(self.stamp(), [head, "baseline"])
        self.assertEqual(self.lines("builds"), [])

    def test_no_change_does_nothing_and_prints_nothing(self) -> None:
        self.baseline()
        result = self.run_script()
        self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "", ""))
        self.assertEqual(self.lines("builds"), [])

    def test_a_change_outside_the_app_path_is_not_built(self) -> None:
        base = self.baseline()
        self.commit("docs only", "docs/note.md", "note\n")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.lines("builds"), [])
        self.assertEqual(self.stamp(), [base, "baseline"])

    def test_a_new_sha_is_built_once_installed_and_its_worktree_removed(self) -> None:
        self.baseline()
        sha = self.app_change(1)
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.lines("builds"), [sha])
        self.assertEqual(self.lines("installs"), [sha])
        self.assertEqual(self.stamp(), [sha, "installed"])
        self.assert_no_worktrees()
        self.assertEqual(list((self.state / "staged").iterdir()), [])
        again = self.run_script()
        self.assertEqual(again.returncode, 0)
        self.assertEqual(self.lines("builds"), [sha], "a revision is built once")

    def test_high_load_defers_until_it_drops(self) -> None:
        base = self.baseline()
        sha = self.app_change(1)
        high = self.run_script(FAKE_LOAD15="16.00")
        self.assertEqual(high.returncode, 0)
        self.assertIn("deferred: 15-minute load is 16.00", high.stdout)
        self.assertEqual(self.lines("builds"), [])
        self.assertEqual(self.stamp(), [base, "baseline"])
        self.run_script(FAKE_LOAD15="15.99")
        self.assertEqual(self.lines("builds"), [sha])

    def test_a_busy_lease_defers_the_build(self) -> None:
        base = self.baseline()
        self.app_change(1)
        result = self.run_script(FAKE_LEASE="busy")
        self.assertEqual(result.returncode, 0)
        self.assertIn("deferred: no build lease is free", result.stdout)
        self.assertEqual(self.lines("builds"), [])
        self.assertEqual(self.stamp(), [base, "baseline"])

    def test_a_failed_build_stamps_the_sha_and_sends_one_notice(self) -> None:
        self.baseline()
        sha = self.app_change(1)
        result = self.run_script(FAKE_BUILD_RC="3")
        self.assertEqual(result.returncode, 1)
        self.assertEqual(self.stamp(), [sha, "failed"])
        self.assertEqual(self.lines("installs"), [], "a failed build never reaches the install")
        self.assert_no_worktrees()
        for _ in range(2):
            self.assertEqual(self.run_script().returncode, 0)
        self.assertEqual(self.lines("builds"), [sha], "a failed revision is not retried")
        notices = self.lines("notices")
        self.assertEqual(len(notices), 1, notices)
        self.assertIn(f"[ta-mac-autobuild {sha}]", notices[0])
        self.assertIn("--kind blocker", notices[0])
        newer = self.app_change(2)
        self.run_script()
        self.assertEqual(self.lines("builds"), [sha, newer], "a new revision is built")

    def test_an_unsent_notice_is_sent_once_by_a_later_run(self) -> None:
        self.baseline()
        sha = self.app_change(1)
        self.run_script(FAKE_BUILD_RC="3", FAKE_NOTIFY_RC="1")
        self.assertEqual(self.lines("notices"), [])
        self.run_script()
        self.run_script()
        notices = self.lines("notices")
        self.assertEqual(len(notices), 1, notices)
        self.assertIn(sha, notices[0])

    def test_a_failed_install_stamps_the_sha_failed(self) -> None:
        self.baseline()
        sha = self.app_change(1)
        result = self.run_script(FAKE_INSTALL="refused")
        self.assertEqual(result.returncode, 1)
        self.assertEqual(self.stamp(), [sha, "failed"])
        self.assertEqual(len(self.lines("notices")), 1)

    def test_while_the_app_runs_the_build_stays_staged_then_installs(self) -> None:
        self.baseline()
        sha = self.app_change(1)
        for mode in ("running", "running", "ci"):
            result = self.run_script(FAKE_INSTALL=mode)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(self.stamp(), [sha, "staged"])
            self.assertTrue((self.state / "staged" / sha / "Trusty Assistants.app").is_dir())
        self.assertIn("the app is running", self.run_script(FAKE_INSTALL="running").stdout)
        self.assertEqual(self.run_script(FAKE_INSTALL="ok").returncode, 0)
        self.assertEqual(self.stamp(), [sha, "installed"])
        self.assertEqual(self.lines("builds"), [sha], "a staged build is never rebuilt")
        self.assertEqual(self.lines("notices"), [])
        self.assert_no_worktrees()

    def test_a_newer_revision_replaces_a_staged_build(self) -> None:
        self.baseline()
        old = self.app_change(1)
        self.run_script(FAKE_INSTALL="running")
        new = self.app_change(2)
        self.run_script(FAKE_INSTALL="ok")
        self.assertEqual(self.lines("builds"), [old, new])
        self.assertEqual(self.stamp(), [new, "installed"])
        self.assertFalse((self.state / "staged" / old).exists())

    def test_a_run_that_died_mid_build_stamps_that_sha_failed(self) -> None:
        self.baseline()
        sha = self.app_change(1)
        (self.state / "stamp").write_text(f"{sha} building\n")
        result = self.run_script()
        self.assertEqual(result.returncode, 1)
        self.assertEqual(self.stamp(), [sha, "failed"])
        self.assertEqual(self.lines("builds"), [])
        self.assertEqual(len(self.lines("notices")), 1)

    # ---- fix round: notices, exit 3, time limits, lease store, lock -----

    def test_a_notice_owed_for_an_older_failed_sha_survives_a_newer_stamp(self) -> None:
        self.baseline()
        failed = self.app_change(1)
        self.run_script(FAKE_BUILD_RC="3", FAKE_NOTIFY_RC="1")
        newer = self.app_change(2)
        self.run_script(FAKE_NOTIFY_RC="1")
        self.assertEqual(self.stamp(), [newer, "installed"])
        self.assertEqual(self.lines("notices"), [])
        for _ in range(2):
            self.run_script()
        notices = self.lines("notices")
        self.assertEqual(len(notices), 1, notices)
        self.assertIn(f"[ta-mac-autobuild {failed}]", notices[0])

    def test_two_failed_shas_each_get_one_notice(self) -> None:
        self.baseline()
        first = self.app_change(1)
        self.run_script(FAKE_BUILD_RC="3", FAKE_NOTIFY_RC="1")
        second = self.app_change(2)
        self.run_script(FAKE_BUILD_RC="3", FAKE_NOTIFY_RC="1")
        for _ in range(2):
            self.run_script()
        notices = self.lines("notices")
        self.assertEqual(len(notices), 2, notices)
        self.assertEqual(sum(first in n for n in notices), 1)
        self.assertEqual(sum(second in n for n in notices), 1)

    def test_installer_exit_3_is_installed_with_a_failed_cleanup(self) -> None:
        self.baseline()
        sha = self.app_change(1)
        result = self.run_script(FAKE_INSTALL="cleanup")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.stamp(), [sha, "installed"])
        self.assertIn("clean-up failed", result.stdout)
        self.assertEqual(self.lines("notices"), [])

    def test_a_build_past_its_time_limit_fails_and_leaves_no_child(self) -> None:
        self.baseline()
        sha = self.app_change(1)
        result = self.run_script(timeout=30, FAKE_BUILD_HANG="1",
                                 TA_AUTOBUILD_TEST_ONLY_BUILD_LIMIT_S="2")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(self.stamp(), [sha, "failed"])
        self.assertIn("timed out", result.stdout)
        self.assert_children_gone()
        self.assert_no_worktrees()

    def test_a_fetch_past_its_time_limit_leaves_the_stamp(self) -> None:
        base = self.baseline()
        self.app_change(1)
        result = self.run_script(timeout=30, FAKE_FETCH_HANG="1",
                                 TA_AUTOBUILD_TEST_ONLY_FETCH_LIMIT_S="2")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("deferred: git fetch", result.stdout)
        self.assertEqual(self.stamp(), [base, "baseline"])
        self.assertEqual(self.lines("builds"), [])
        self.assert_children_gone()

    def test_an_unusable_lease_store_refuses_the_build(self) -> None:
        base = self.baseline()
        self.app_change(1)
        result = self.run_script(FAKE_LEASE="unusable")
        self.assertEqual(result.returncode, 0)
        self.assertIn("deferred: the build lease store is unusable", result.stdout)
        self.assertEqual(self.lines("builds"), [])
        self.assertEqual(self.stamp(), [base, "baseline"])

    def test_a_lock_naming_a_reused_or_empty_pid_does_not_stall(self) -> None:
        self.baseline()
        sha = self.app_change(1)
        (self.state / "lock").mkdir(exist_ok=True)
        (self.state / "lock/pid").write_text(f"{os.getpid()}\n")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.lines("builds"), [sha])

    def test_a_live_lock_is_not_taken(self) -> None:
        self.baseline()
        self.app_change(1)
        with open(self.state / "run.lock", "a") as held:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
            result = self.run_script()
        self.assertEqual((result.returncode, result.stdout), (0, ""))
        self.assertEqual(self.lines("builds"), [])


class LaunchAgentTemplate(unittest.TestCase):
    """The LaunchAgent template passes the local signing settings (#14911).

    Why: the build worktree is clean, so without Config/Local.xcconfig it builds
    the neutral bundle id and the installer refuses it on a Mac with local
    prefixes.
    """

    ROOT = SCRIPT.parents[1]
    PLIST = ROOT / "scripts/launchd/com.trusty.ta-mac-autobuild.plist"
    README = ROOT / "assistants-app-native/README.md"
    SIGNING = ("TA_AUTOBUILD_LOCAL_XCCONFIG", "TRUSTY_MAC_PROVISIONING_PROFILE")

    def test_the_template_passes_the_local_signing_settings(self) -> None:
        text = self.PLIST.read_text()
        env = plistlib.loads(text.encode())["EnvironmentVariables"]
        header = text.split("-->", 1)[0]
        readme = self.README.read_text()
        for name in self.SIGNING:
            self.assertIn(name, env, f"the template does not set {name}")
            self.assertIn(name, readme, f"the README does not name {name}")
        for placeholder in set(re.findall(r"__[A-Z_]+__", text.split("-->", 1)[1])):
            self.assertIn(placeholder, header, f"{placeholder} is not explained")


if __name__ == "__main__":
    unittest.main()
