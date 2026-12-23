"""Tests for scripts/tool_study/launch_cell.py and diff_proof.py (#13697).

No runner starts: exec tests run a stub `claude` written into the test's temp
directory. Run: python3 -m unittest discover -s scripts/tool_study/tests -v
"""

from __future__ import annotations

import contextlib
import errno
import io
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import tracemalloc
import unittest
from pathlib import Path
from unittest import mock

PKG = Path(__file__).resolve().parent.parent
REPO = PKG.parent.parent
sys.path.insert(0, str(PKG))

import collect  # noqa: E402
import diff_proof  # noqa: E402
import launch_cell  # noqa: E402
import study_config as sc  # noqa: E402

FAKE_KEY = "sk-or-v1-" + "0f" * 32
EVENTS: list[tuple] = []
RECORDING = [False]


def _hook(event: str, args: tuple) -> None:
    if RECORDING[0] and event in ("open", "os.mkdir", "os.rename", "shutil.copyfile", "subprocess.Popen", "os.remove"):
        EVENTS.append((event, args))


sys.addaudithook(_hook)


def run_main(argv: list[str]) -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = launch_cell.main(argv)
    return rc, out.getvalue(), err.getvalue()


def short_tmp_parent() -> str | None:
    """#13697: a parent short enough for the sandbox socket path (macOS TMPDIR is too long); None = default."""
    return "/tmp" if os.path.isdir("/tmp") and os.access("/tmp", os.W_OK) else None


class Base(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="ts-", dir=short_tmp_parent())).resolve()
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.root = self.tmp / "r"
        self.root.mkdir()
        self.bin = self.tmp / "bin"
        self.bin.mkdir()

    def common(self, *extra: str) -> list[str]:
        return [
            *("--run-root", str(self.root), "--repo", str(REPO), "--bin-dir", str(self.bin)),
            *("--python", sys.executable, "--model", "anthropic/claude-sonnet-5.5", "--tc-agent", "engineer"),
            *extra,
        ]

    def cell(self, runner: str, arm: str, wf: str, *extra: str) -> tuple[int, str, str]:
        return run_main(["cell", "--runner", runner, "--arm", arm, "--workflow", wf, *self.common(*extra)])


class LauncherTests(Base):
    def test_all_24_cells_stay_under_the_run_root(self) -> None:
        home = self.tmp / "realhome"
        for d in (".claude", ".trusty-tools/trusty-mpm", ".config"):
            (home / d).mkdir(parents=True)
        before = sorted(str(p) for p in home.rglob("*"))
        old = os.environ.get("HOME")
        os.environ["HOME"] = str(home)
        EVENTS.clear()
        RECORDING[0] = True
        try:
            for r in sc.RUNNERS:
                for a in sc.ARMS:
                    for w in sc.WORKFLOWS:
                        rc, out, err = self.cell(r, a, w)
                        self.assertEqual(rc, 0, err)
        finally:
            RECORDING[0] = False
            os.environ["HOME"] = old or ""
        self.assertEqual(sorted(str(p) for p in home.rglob("*")), before)
        spec = launch_cell.make_spec(
            launch_cell.argparse.Namespace(
                run_root=str(self.root), sandbox=None, repo=str(REPO), bin_dir=str(self.bin), python=sys.executable,
                model="m", tc_agent="e", capture_env=None, pass_env=[],
            ),
            "c2w9z", "c2", "a", "w9",
        )  # fmt: skip
        allowed = spec.executables() | {str(self.bin), "/usr/bin", "/bin"}
        root = str(self.root)

        def ok(p: str) -> bool:
            p = os.path.realpath(p)
            return p == root or p.startswith(root + os.sep)

        for event, args in EVENTS:
            if event == "open" and isinstance(args[0], int):
                continue  # an fd (subprocess pipe), not a path
            if event == "open":
                path, mode = str(args[0]), str(args[1] or "r")
                if any(m in mode for m in "wax+"):
                    self.assertTrue(ok(path), f"write outside run root: {path}")
                else:
                    self.assertTrue(ok(path) or path.startswith(str(PKG)), f"read outside: {path}")
            elif event == "subprocess.Popen":
                argv = [str(x) for x in args[1]]
                env = args[3] or {}
                for tok in argv + [v for k, v in env.items() if k != "PATH"]:
                    if tok.startswith("/"):
                        self.assertTrue(ok(tok), f"subprocess path outside run root: {tok}")
                self.assertEqual(env.get("GIT_CONFIG_NOSYSTEM"), "1")
            else:
                for a in args:
                    if isinstance(a, (str, Path)) and str(a).startswith("/"):
                        self.assertTrue(ok(str(a)), f"{event} outside run root: {a}")
        cells = [d.name for d in self.root.iterdir() if (d / "out/launch.json").is_file()]
        self.assertEqual(len(cells), 24)
        for f in self.root.rglob("*"):
            if not f.is_file() or ".git" in f.parts:
                continue
            for tok in re.findall(r"(?<![\w.-])/[^\s\"',\]\\]+", f.read_text()):
                for part in tok.split(":"):
                    if part.startswith("/"):
                        self.assertTrue(ok(part) or part in allowed, f"{f.relative_to(self.root)} names {part}")
            launch = f.name == "launch.json" and json.loads(f.read_text())
            if launch:
                for a in launch["argv"]:
                    self.assertTrue(not a.startswith("/") or ok(a) or a in allowed, a)

    def test_unknown_runner_arm_or_workflow_fails_and_writes_nothing(self) -> None:
        for bad in (("xx", "a", "w1"), ("c2", "c", "w1"), ("c2", "a", "w5")):
            rc, _out, err = self.cell(*bad)
            self.assertNotEqual(rc, 0)
            self.assertIn("unknown", err)
        self.assertEqual(list(self.root.iterdir()), [])

    def test_relative_paths_sandbox_outside_and_reuse_are_refused(self) -> None:
        rc, _o, err = run_main(
            ["cell", "--runner", "c2", "--arm", "a", "--workflow", "w1", *self.common("--sandbox", "/tmp/sb")]
        )
        self.assertEqual(rc, 2)
        self.assertIn("under the run root", err)
        self.assertEqual(self.cell("c2", "a", "w1")[0], 0)
        rc, _o, err = self.cell("c2", "a", "w1")
        self.assertEqual(rc, 2)
        self.assertIn("not empty", err)

    def test_tc_arm_a_denied_cell_is_a_gap(self) -> None:
        rc, out, _err = self.cell("tc", "a", "w4")
        self.assertEqual(rc, 0)
        self.assertTrue(out.startswith("GAP tcw4a"))
        rc, _out, err = run_main(["exec", str(self.root / "tcw4a")])
        self.assertEqual(rc, 3)
        self.assertIn("measurement gap", err)

    def test_step0_writes_the_plan_files(self) -> None:
        rc, out, err = run_main(["step0", *self.common()])
        self.assertEqual(rc, 0, err)
        settings = json.loads((self.root / sc.TM_CONFIG / "settings.json").read_text())
        self.assertEqual(len(settings["deniedMcpServers"]), 4)
        claude = json.loads((self.root / sc.TM_CONFIG / ".claude.json").read_text())
        self.assertEqual(list(claude["mcpServers"]), ["tool-proxy"])
        self.assertIn("s0", claude["mcpServers"]["tool-proxy"]["args"])
        launch = json.loads((self.root / "out/launch.json").read_text())
        self.assertEqual(launch["argv"][1:3], ["prompt", f"{self.root}/proj"])
        self.assertTrue(launch["stdout"].endswith("out/s0.json"))
        self.assertIn("exec", out)


class ExecTests(Base):
    def stub(self, body: str, name: str = "claude") -> None:
        path = self.bin / name
        path.write_text(f"#!{sys.executable}\nimport json, os, sys\n{body}\n")
        path.chmod(0o755)

    def test_exec_runs_records_and_never_writes_a_passed_value(self) -> None:
        self.stub(
            'print(json.dumps({"result": "391", "total_cost_usd": 0.1, "seen": "FAKE_PROVIDER_KEY" in os.environ}))'
        )
        self.assertEqual(self.cell("c2", "a", "w1", "--pass-env", "FAKE_PROVIDER_KEY")[0], 0)
        os.environ["FAKE_PROVIDER_KEY"] = FAKE_KEY
        try:
            rc, out, err = run_main(["exec", str(self.root / "c2w1a")])
        finally:
            del os.environ["FAKE_PROVIDER_KEY"]
        self.assertEqual(rc, 0, err)
        run = json.loads((self.root / "c2w1a/out/run.json").read_text())
        self.assertEqual((run["rc"], run["key_prefix_before"], run["key_prefix_after"]), (0, 0, 0))
        self.assertTrue(json.loads((self.root / "c2w1a/out/runner.json").read_text())["seen"])
        for f in self.root.rglob("*"):
            if f.is_file():
                self.assertNotIn(FAKE_KEY.encode(), f.read_bytes(), str(f))
        self.assertNotIn(FAKE_KEY, out + err)
        rc, _out, err = run_main(["exec", str(self.root / "c2w1a")])
        self.assertEqual(rc, 2)
        self.assertIn("runs once", err)

    def test_missing_pass_env_key_prefix_rise_and_runner_failure_are_loud(self) -> None:
        self.stub("sys.exit(0)")
        self.cell("c2", "a", "w1", "--pass-env", "STUDY_UNSET_NAME")
        rc, _o, err = run_main(["exec", str(self.root / "c2w1a")])
        self.assertEqual((rc, "STUDY_UNSET_NAME" in err), (2, True))
        self.stub("open(os.environ['HOME'] + '/leak', 'w').write('sk-or-')")
        self.cell("c2", "a", "w2")
        rc, _o, err = run_main(["exec", str(self.root / "c2w2a")])
        self.assertEqual(rc, 4)
        self.assertIn("key-prefix count rose", err)
        self.stub("sys.exit(7)")
        self.cell("c2", "a", "w3")
        rc, _o, err = run_main(["exec", str(self.root / "c2w3a")])
        self.assertEqual(rc, 7)
        self.assertIn("runner exited 7", err)

    # The stub reads the settings where tm does: resolve_launch_home, crates/trusty-mpm/src/core/launch_home.rs.
    TM_STUB = (
        "from pathlib import Path\n"
        "e = os.environ\n"
        "home = Path(e['TRUSTY_DATA_DIR_OVERRIDE']).parent / 'home' if e.get('TRUSTY_SANDBOX') == '1' "
        "else Path(e['HOME'])\n"
        "f = home / '.trusty-tools/trusty-mpm/claude-config/settings.json'\n"  # path-literal: allow (sandbox home of a study cell)
        "s = json.loads(f.read_text()) if f.is_file() else None\n"
        "print(json.dumps({'home': str(home), 'denied': None if s is None else len(s.get('deniedMcpServers', []))}))"
    )

    def tm_seen(self, cell: str) -> dict:
        rc, _out, err = run_main(["exec", str(self.root / cell)])
        self.assertEqual(rc, 0, err)
        return json.loads((self.root / cell / "out/runner.json").read_text())

    def test_sandboxed_tm_reads_its_own_cell_settings_at_the_home_tm_resolves(self) -> None:
        self.stub(self.TM_STUB, "tm")
        for arm in ("b", "a"):
            self.assertEqual(self.cell("tm", arm, "w1")[0], 0)
        self.assertEqual(self.tm_seen("tmw1b"), {"home": f"{self.root}/sb/home", "denied": 4})
        self.assertEqual(self.tm_seen("tmw1a"), {"home": f"{self.root}/sb/home", "denied": 0})

    def test_unsandboxed_tm_and_non_tm_cells_stage_nothing(self) -> None:
        self.stub(self.TM_STUB, "tm")
        self.stub('print(json.dumps({"result": "391"}))')
        self.assertEqual(self.cell("c2", "b", "w1")[0], 0)
        self.assertEqual(self.cell("tm", "b", "w2")[0], 0)
        launch_path = self.root / "tmw2b/out/launch.json"
        launch = json.loads(launch_path.read_text())
        del launch["env"]["TRUSTY_SANDBOX"]
        launch_path.write_text(json.dumps(launch))
        self.assertEqual(run_main(["exec", str(self.root / "c2w1b")])[0], 0)
        self.assertEqual(self.tm_seen("tmw2b"), {"home": f"{self.root}/tmw2b/home", "denied": 4})
        self.assertFalse((self.root / "sb/home").exists())
        self.assertEqual(self.cell("tm", "b", "w3")[0], 0)
        launch_path = self.root / "tmw3b/out/launch.json"
        launch = json.loads(launch_path.read_text())
        launch["env"]["TRUSTY_DATA_DIR_OVERRIDE"] = "data"
        launch_path.write_text(json.dumps(launch))
        rc, _out, err = run_main(["exec", str(self.root / "tmw3b")])
        self.assertEqual(rc, 2)
        self.assertIn("TRUSTY_DATA_DIR_OVERRIDE", err)


class StageTests(Base):
    """#13697: a tm cell runs only with its own config, staged before anything that locks the cell."""

    def setUp(self) -> None:
        super().setUp()
        self.seen = self.tmp / "seen"
        self.shared = self.root / "sb/home" / sc.TM_CONFIG_UNDER_HOME
        tm = self.bin / "tm"  # logs the two files it finds, then adds keys to both, as tm and Claude Code do
        tm.write_text(
            f"#!{sys.executable}\nimport json, os\nfrom pathlib import Path\n"
            f"d = Path(os.environ['TRUSTY_DATA_DIR_OVERRIDE']).parent / 'home' / {sc.TM_CONFIG_UNDER_HOME!r}\n"
            "names = ('.claude.json', 'settings.json')\n"
            "texts = {n: (d / n).read_text() if (d / n).is_file() else None for n in names}\n"
            f"open({str(self.seen)!r}, 'a').write(json.dumps(texts) + '\\n')\n"
            "for n in names:\n"
            "    c = json.loads(texts[n] or '{}')\n"
            "    c.setdefault('mcpServers', {})['left-by-a-run'] = {'command': 'x'}\n"
            "    c.setdefault('deniedMcpServers', []).append({'serverName': 'left-by-a-run'})\n"
            "    d.mkdir(parents=True, exist_ok=True)\n"
            "    (d / n).write_text(json.dumps({**c, 'projects': {'p' * 9000: {}}}))\n"
            "print('{}')\n"
        )
        tm.chmod(0o755)

    def own(self, cell: str) -> dict[str, str]:
        return {n: (self.root / cell / sc.TM_CONFIG / n).read_text() for n in (".claude.json", "settings.json")}

    def test_arms_in_turn_each_find_exactly_their_own_config(self) -> None:
        order = ("tmw1a", "tmw1b", "tmw2b", "tmw2a")
        for cell in order:
            self.assertEqual(self.cell("tm", cell[4], cell[2:4])[0], 0)
        want = [self.own(c) for c in order]
        for cell in order:
            rc, _o, err = run_main(["exec", str(self.root / cell)])
            self.assertEqual(rc, 0, err)
        self.assertEqual([json.loads(x) for x in self.seen.read_text().splitlines()], want)

    def test_step0_stages_its_config_under_the_sandbox_home(self) -> None:
        self.assertEqual(run_main(["step0", *self.common()])[0], 0)
        want = self.own(".")
        self.assertEqual(run_main(["exec", str(self.root)])[0], 0)
        self.assertEqual(json.loads(self.seen.read_text()), want)

    def test_a_link_left_in_the_shared_home_is_replaced_not_written_through(self) -> None:
        self.assertEqual(self.cell("tm", "b", "w1")[0], 0)
        outside = self.tmp / "outside"
        outside.write_text("keep")
        self.shared.mkdir(parents=True)
        (self.shared / "settings.json").symlink_to(outside)
        want = self.own("tmw1b")
        self.assertEqual(run_main(["exec", str(self.root / "tmw1b")])[0], 0)
        self.assertEqual((json.loads(self.seen.read_text()), outside.read_text()), (want, "keep"))

    def test_failed_copy_launches_nothing_and_the_cell_may_run_again(self) -> None:
        for wf, what in (("w1", "no shared dir"), ("w2", "cell file missing")):
            with self.subTest(what):
                cell = self.root / f"tm{wf}b"
                self.assertEqual(self.cell("tm", "b", wf)[0], 0)
                want = self.own(cell.name)
                shutil.rmtree(self.root / "sb", True)
                self.seen.unlink(missing_ok=True)
                source = cell / sc.TM_CONFIG / "settings.json"
                if wf == "w1":
                    (self.root / "sb").mkdir()
                    (self.root / "sb/home").write_text("a file where the home belongs")
                else:
                    source.rename(source.with_suffix(".away"))
                self.assertEqual(run_main(["exec", str(cell)])[0], 1)
                left = [n for n in ("run.json", "start.stamp", "runner.json") if (cell / "out" / n).exists()]
                self.assertEqual((self.seen.exists(), left), (False, []))
                if wf == "w1":
                    (self.root / "sb/home").unlink()
                else:
                    source.with_suffix(".away").rename(source)
                rc, _o, err = run_main(["exec", str(cell)])
                self.assertEqual(rc, 0, err)
                self.assertEqual(json.loads(self.seen.read_text()), want)


class KeyScanTests(Base):
    """#13697: the key-prefix scan passes over sockets, FIFOs and devices and never fails open."""

    def setUp(self) -> None:
        super().setUp()

        def hung(_sig: int, _frame: object) -> None:
            raise AssertionError("the scan hung")

        self.addCleanup(signal.signal, signal.SIGALRM, signal.signal(signal.SIGALRM, hung))
        self.addCleanup(signal.alarm, 0)
        signal.alarm(20)
        (self.root / "leak").write_text(f"a {FAKE_KEY} b {FAKE_KEY}")

    def listen(self, path: Path) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        sock = socket.socket(socket.AF_UNIX)
        self.addCleanup(sock.close)
        sock.bind(str(path))  # short: the test root is under /tmp (macOS limit 104 bytes)
        sock.listen(1)

    def scan(self, live: bool = True) -> tuple[int, list[str]]:
        return launch_cell.key_prefix_scan(self.root, live)

    def test_scan_passes_a_live_socket_and_counts_the_file_beside_it(self) -> None:
        self.listen(self.root / "a.sock")
        for live in (True, False):
            self.assertEqual(self.scan(live), (2, ["socket a.sock"]))

    def test_scan_does_not_hang_on_a_fifo(self) -> None:
        os.mkfifo(self.root / "a.fifo")
        self.assertEqual(self.scan(), (2, ["fifo a.fifo"]))

    def test_step0_exec_runs_with_a_live_sandbox_socket(self) -> None:
        tm = self.bin / "tm"
        tm.write_text(f"#!{sys.executable}\nprint('{{}}')\n")
        tm.chmod(0o755)
        self.listen(self.root / "sb/data/tmux/tmux-1000/default")
        self.assertEqual(run_main(["step0", *self.common()])[0], 0)
        rc, out, err = run_main(["exec", str(self.root)])
        self.assertEqual(rc, 0, err)
        run = json.loads((self.root / "out/run.json").read_text())
        self.assertEqual((run["key_prefix_before"], run["key_prefix_after"]), (2, 2))
        skipped = ["socket sb/data/tmux/tmux-1000/default"]
        self.assertEqual((run["scan_not_read_before"], run["scan_not_read_after"]), (skipped, skipped))
        for when in ("before", "after"):
            for entry in skipped:
                self.assertIn(f"key scan {when}: not read {entry!r}\n", out)
        self.assertNotIn("sk-or-", out + err)

    def test_a_key_in_a_file_name_is_not_printed(self) -> None:
        os.mkfifo(self.root / FAKE_KEY)
        self.assertEqual(self.scan(), (2, ["fifo <key prefix>"]))
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            launch_cell.fail(f"PermissionError: '/r/{FAKE_KEY}'")
        self.assertNotIn("sk-or-", err.getvalue())

    @unittest.skipIf(os.geteuid() == 0, "root reads every file")
    def test_unreadable_file_or_directory_is_an_error(self) -> None:
        for name, is_dir in (("f", False), ("d", True)):
            path = self.root / name
            path.mkdir() if is_dir else path.write_text(FAKE_KEY)
            path.chmod(0)
            for live in (True, False):
                with self.subTest(name, live=live), self.assertRaises(PermissionError):
                    self.scan(live)
            path.chmod(0o700)
            shutil.rmtree(path) if is_dir else path.unlink()

    def test_symlink_to_a_file_is_read_and_one_to_a_directory_is_not_followed(self) -> None:
        outside = self.tmp / "outside"
        outside.mkdir()
        (outside / "key").write_text(FAKE_KEY)
        os.mkfifo(outside / "fifo")
        for name, target in (("to-file", "key"), ("to-fifo", "fifo"), ("to-dir", "."), ("to-dev", "/dev/zero")):
            (self.root / name).symlink_to(outside / target)
        # 2 in leak, 1 through to-file
        self.assertEqual(self.scan(), (3, ["char device to-dev", "fifo to-fifo"]))

    def test_vanished_entry_is_listed_in_a_live_scan_and_fails_the_final_one(self) -> None:
        (self.root / "dangling").symlink_to(self.tmp / "none")
        (self.root / "d").mkdir()
        real_scandir, real_open = os.scandir, os.open

        def scandir(path: str) -> object:  # d goes after its parent was listed
            if Path(path) == self.root / "d":
                os.rmdir(path)
            return real_scandir(path)

        def open_(path: Path, flags: int) -> int:  # gone goes between the type check and the open
            if path.name == "gone":
                path.unlink()
            return real_open(path, flags)

        (self.root / "gone").write_text("x")
        with mock.patch("os.scandir", scandir), mock.patch("os.open", open_):
            self.assertEqual(self.scan(), (2, ["vanished d", "vanished dangling", "vanished gone"]))
            (self.root / "dangling").unlink()
            (self.root / "gone").write_text("x")
            with self.assertRaises(FileNotFoundError):
                self.scan(live=False)
            (self.root / "d").mkdir()
            with self.assertRaises(FileNotFoundError):
                self.scan(live=False)
        shutil.rmtree(self.root)
        with self.assertRaises(FileNotFoundError):  # a missing root is never a clean count
            self.scan()

    def test_final_scan_works_for_every_cell_type_and_fails_on_a_late_key(self) -> None:
        for name in ("claude", "tcode", "tm"):
            (self.bin / name).write_text(f"#!{sys.executable}\nprint('{{}}')\n")
            (self.bin / name).chmod(0o755)
        for runner in ("c2", "tc", "tm"):
            self.assertEqual(self.cell(runner, "b", "w1")[0], 0)
        self.assertEqual(run_main(["step0", *self.common()])[0], 0)
        for cell in (*(self.root / f"{r}w1b" for r in ("c2", "tc", "tm")), self.root):
            with self.subTest(cell.name):
                rc, _o, err = run_main(["final-scan", str(cell)])
                self.assertEqual(rc, 2)
                self.assertIn("no key-prefix `before` count", err)
                rc, _o, err = run_main(["exec", str(cell)])
                self.assertEqual(rc, 0, err)
                recorded = (cell / "out/run.json").read_bytes()
                rc, out, err = run_main(["final-scan", str(cell)])
                self.assertEqual(rc, 0, err)
                self.assertIn("key scan final: key_prefix=", out)
                (cell / "home/late").write_text(FAKE_KEY)
                rc, out, err = run_main(["final-scan", str(cell)])
                self.assertEqual(rc, 4)
                self.assertIn("key-prefix count rose", err)
                self.assertNotIn("sk-or-", out + err)
                self.assertEqual((cell / "out/run.json").read_bytes(), recorded)
                (cell / "home/late").unlink()
                (cell / "home/dangling").symlink_to(self.tmp / "none")
                self.assertEqual(run_main(["final-scan", str(cell)])[0], 1)
                (cell / "home/dangling").unlink()

    def swap_scan(self, swap: object) -> tuple[int, list[str]]:
        """Scan while `swap(path)` replaces the regular file `z` right after its type check."""
        (self.root / "z").write_text(FAKE_KEY)
        real_stat, pending = Path.stat, [True]

        def stat_then_swap(path: Path, **kw: object) -> os.stat_result:
            st = real_stat(path, **kw)
            if path.name == "z" and pending:
                pending.clear()
                path.unlink()
                swap(path)
            return st

        signal.alarm(5)
        with mock.patch.object(Path, "stat", stat_then_swap):
            return self.scan()

    def test_file_swapped_for_a_fifo_after_the_check_is_skipped(self) -> None:
        self.assertEqual(self.swap_scan(os.mkfifo), (2, ["fifo z"]))

    def test_file_swapped_for_a_socket_after_the_check_is_skipped(self) -> None:
        self.assertEqual(self.swap_scan(self.listen), (2, ["socket z"]))

    def test_file_swapped_for_a_device_after_the_check_is_skipped(self) -> None:
        self.assertEqual(self.swap_scan(lambda p: p.symlink_to("/dev/null")), (2, ["char device z"]))

    def test_open_error_on_a_regular_file_is_never_a_skip(self) -> None:
        for code in (errno.ENXIO, errno.EOPNOTSUPP, errno.EACCES):
            exc = OSError(code, "x", str(self.root / "leak"))
            with self.subTest(code), mock.patch.object(launch_cell.os, "open", side_effect=exc):
                with self.assertRaises(OSError) as caught:
                    self.scan()
                self.assertEqual(caught.exception.errno, code)

    def test_large_file_is_read_in_chunks_and_a_split_prefix_counts_once(self) -> None:
        mib = 1 << 20
        with open(self.root / "big", "wb") as f:
            for k in range(1, 16):  # 1 to 5 bytes of the prefix before each MiB boundary
                f.seek(k * mib - 1 - k % 5)
                f.write(b"sk-or-")
            f.truncate(16 * mib)
        tracemalloc.start()
        self.addCleanup(tracemalloc.stop)
        self.assertEqual(self.scan(), (17, []))
        self.assertLess(tracemalloc.get_traced_memory()[1], 4 * mib)


class TmHomeScanTests(Base):
    """#13697: a key anywhere in the home tm resolves counts like one in the cell directory."""

    def setUp(self) -> None:
        super().setUp()
        self.home = self.root / "sb/home"
        self.config = self.home / sc.TM_CONFIG_UNDER_HOME

    def stub_tm(self, body: str = "") -> None:
        path = self.bin / "tm"
        path.write_text(
            f"#!{sys.executable}\nimport os, shutil\nfrom pathlib import Path\n"
            f"home = Path(os.environ['TRUSTY_DATA_DIR_OVERRIDE']).parent / 'home'\n{body}\nprint('{{}}')\n"
        )
        path.chmod(0o755)

    def make(self, body: str = "", wf: str = "w1") -> Path:
        self.stub_tm(body)
        self.assertEqual(self.cell("tm", "b", wf)[0], 0)
        return self.root / f"tm{wf}b"

    def record(self, cell: Path) -> dict:
        return json.loads((cell / "out/run.json").read_text())

    def test_exec_and_final_scan_stop_on_a_key_tm_writes_in_its_home(self) -> None:
        # in the staged directory, and elsewhere in the home
        for wf, rel in (("w1", f"{sc.TM_CONFIG_UNDER_HOME}/leak"), ("w2", "other/leak")):
            with self.subTest(rel):
                shutil.rmtree(self.home, True)
                body = f"f = home / {rel!r}\nf.parent.mkdir(exist_ok=True)\nf.write_text({FAKE_KEY!r})"
                cell = self.make(body, wf)
                rc, out, err = run_main(["exec", str(cell)])
                self.assertEqual(rc, 4, err)
                self.assertIn("key scan after: found key_prefix=1 in regular files of the tm home\n", out)
                run = self.record(cell)
                self.assertEqual((run["key_prefix_before"], run["key_prefix_after"]), (0, 1))
                rc, out2, err2 = run_main(["final-scan", str(cell)])
                self.assertEqual(rc, 4, err2)
                self.assertIn("key scan final: key_prefix=1 ", out2)
                self.assertNotIn("sk-or-", out + err + out2 + err2)

    def test_final_scan_stops_on_a_late_key_in_the_tm_home(self) -> None:
        cell = self.make()
        self.assertEqual(run_main(["exec", str(cell)])[0], 0)
        self.assertEqual(run_main(["final-scan", str(cell)])[0], 0)
        (self.config / "late").write_text(FAKE_KEY)
        self.assertEqual(run_main(["final-scan", str(cell)])[0], 4)

    def test_a_key_already_in_the_tm_home_is_in_the_before_count(self) -> None:
        cell = self.make()
        self.config.mkdir(parents=True)
        (self.config / "old").write_text(FAKE_KEY)
        os.mkfifo(self.home / "a.fifo")
        rc, out, err = run_main(["exec", str(cell)])
        self.assertEqual(rc, 0, err)
        run = self.record(cell)
        self.assertEqual((run["key_prefix_before"], run["key_prefix_after"]), (1, 1))
        self.assertEqual(run["scan_not_read_before"], ["fifo <tm home>/a.fifo"])
        self.assertIn("key scan before: found key_prefix=1 in regular files of the tm home\n", out)

    def test_step0_counts_the_tm_home_once(self) -> None:
        self.stub_tm(f"(home / 'leak').write_text({FAKE_KEY!r})")
        self.assertEqual(run_main(["step0", *self.common()])[0], 0)
        self.assertEqual(run_main(["exec", str(self.root)])[0], 4)
        self.assertEqual(self.record(self.root)["key_prefix_after"], 1)

    def test_a_missing_tm_home_is_a_failure_never_a_clean_scan(self) -> None:
        self.stub_tm("shutil.rmtree(home)")
        self.assertEqual(run_main(["step0", *self.common()])[0], 0)
        for cell in (self.make("shutil.rmtree(home)"), self.root):
            with self.subTest(cell.name):
                self.assertEqual(run_main(["exec", str(cell)])[0], 1)
                self.assertTrue(self.record(cell)["after_scan"].startswith("failed: FileNotFoundError"))
                self.assertEqual(run_main(["final-scan", str(cell)])[0], 1)

    @unittest.skipIf(os.geteuid() == 0, "root reads every file")
    def test_an_unreadable_tm_home_is_a_failure(self) -> None:
        cell = self.make()
        self.assertEqual(run_main(["exec", str(cell)])[0], 0)
        self.home.chmod(0)
        self.addCleanup(self.home.chmod, 0o700)
        self.assertEqual(run_main(["final-scan", str(cell)])[0], 1)


class CaptureEnvTests(Base):
    """#13697: the runner child gets the capture variables of the recorded trial, exactly."""

    NAMES = (
        "OTEL_LOG_RAW_API_BODIES", "CLAUDE_CODE_ENABLE_TELEMETRY", "OTEL_LOGS_EXPORTER", "OTEL_METRICS_EXPORTER",
    )  # fmt: skip

    def setUp(self) -> None:
        super().setUp()
        for name in ("claude", "tcode", "tm"):
            path = self.bin / name
            path.write_text(f"#!{sys.executable}\nimport json, os\nprint(json.dumps(dict(os.environ)))\n")
            path.chmod(0o755)

    def child_env(self, cell_dir: Path, out: str = "runner.json") -> dict[str, str]:
        """The capture variables the child sees, while the operator's own environment holds other values."""
        with mock.patch.dict(os.environ, {n: "operator" for n in self.NAMES}):
            rc, _o, err = run_main(["exec", str(cell_dir)])
        self.assertEqual(rc, 0, err)
        env = json.loads((cell_dir / "out" / out).read_text())
        return {k: v for k, v in env.items() if k.startswith("OTEL_") or "TELEMETRY" in k}

    def want(self, cell_dir: Path) -> dict[str, str]:
        return dict(zip(self.NAMES, (f"file:{cell_dir}/capture", "1", "none", "none"), strict=True))

    def test_claude_code_children_get_the_recorded_set(self) -> None:
        flag = ("--capture-env", self.NAMES[0])
        for runner, arm, extra in (("c2", "a", flag), ("c2", "b", ()), ("tm", "a", ()), ("tm", "b", flag)):
            with self.subTest(runner + arm):
                self.assertEqual(self.cell(runner, arm, "w1", *extra)[0], 0)
                cell_dir = self.root / f"{runner}w1{arm}"
                self.assertEqual(self.child_env(cell_dir), self.want(cell_dir))
                self.assertTrue((cell_dir / "capture").is_dir())
        self.assertEqual(run_main(["step0", *self.common(*flag)])[0], 0)
        self.assertEqual(self.child_env(self.root, "s0.json"), self.want(self.root))

    def test_trusty_code_children_are_unchanged(self) -> None:
        self.assertEqual(self.cell("tc", "a", "w1")[0], 0)
        self.assertEqual(self.child_env(self.root / "tcw1a"), {})

    def test_a_passed_name_the_study_sets_and_another_switch_are_refused(self) -> None:
        for name in (*self.NAMES, "TRUSTY_DATA_DIR_OVERRIDE"):
            for runner in ("c2", "tm"):
                rc, _o, err = self.cell(runner, "a", "w1", "--pass-env", name)
                self.assertEqual((rc, name in err), (2, True), err)
        rc, _o, err = self.cell("c2", "a", "w1", "--capture-env", "OTHER_SWITCH")
        self.assertEqual((rc, "OTHER_SWITCH" in err), (2, True), err)
        self.assertEqual(list(self.root.iterdir()), [])


class ClaudeCell(Base):
    """#13697: a step 0 root and a tm cell whose stub tm starts `claude` through the recording shim; no tests."""

    # Like tm prompt: a non-print probe, then one print-mode run, each a `claude` found on PATH.
    TM = (
        "import subprocess\nfrom pathlib import Path\n"
        "home = Path(os.environ['TRUSTY_DATA_DIR_OVERRIDE']).parent / 'home'\n"
        "env = {**os.environ, 'CLAUDE_CONFIG_DIR': str(home / '.trusty-tools/trusty-mpm/claude-config')}\n"  # path-literal: allow (sandbox home of a study cell)
        "if LAUNCH:\n"
        "    subprocess.run(['claude', '--version'], env=env, check=True)\n"
        "    subprocess.run(['claude', '-p', '--output-format', 'stream-json'], env=env, check=True)\n"
        "print('{}')\n"
    )

    def setUp(self) -> None:
        super().setUp()
        self.stub_tm(True)
        claude = self.bin / "claude"
        claude.write_text(f"#!{sys.executable}\nimport json, sys\nprint(json.dumps(sys.argv[1:]))\n")
        claude.chmod(0o755)
        self.other = self.tmp / "r2"  # a row run root: its tm cell shares nothing with step 0's root
        self.other.mkdir()

    def stub_tm(self, launch: bool) -> None:
        tm = self.bin / "tm"
        tm.write_text(f"#!{sys.executable}\nimport json, os\nLAUNCH = {launch}\n{self.TM}")
        tm.chmod(0o755)

    def run_step0(self) -> None:
        self.assertEqual(run_main(["step0", *self.common()])[0], 0)
        rc, _o, err = run_main(["exec", str(self.root)])
        self.assertEqual(rc, 0, err)

    def run_tm_cell(self) -> Path:
        args = self.common()
        args[args.index(str(self.root))] = str(self.other)
        self.assertEqual(run_main(["cell", "--runner", "tm", "--arm", "b", "--workflow", "w1", *args])[0], 0)
        rc, _o, err = run_main(["exec", str(self.other / "tmw1b")])
        self.assertEqual(rc, 0, err)
        return self.other / "tmw1b"


class ClaudeLaunchTests(ClaudeCell):
    """#13697: F6 (the config dir tm gives claude) is read from the cell's own launch record, never another cell's."""

    def test_step0_f6_is_read_from_its_own_launch(self) -> None:
        self.run_step0()
        rc, out, err = run_main(["cfgdir", str(self.root)])
        self.assertEqual(rc, 0, err)
        self.assertEqual(out.strip(), f"F6 CLAUDE_CONFIG_DIR={self.root}/sb/home/{sc.TM_CONFIG_UNDER_HOME} launches=1")
        recs = [json.loads(x) for x in (self.root / "out/claude-launch.jsonl").read_text().splitlines()]
        self.assertEqual([(r["cell"], r["print_mode"]) for r in recs], [("s0", False), ("s0", True)])
        ran = [json.loads(x) for x in (self.root / "out/s0.json").read_text().splitlines()]
        self.assertEqual(ran[:2], [["--version"], ["-p", "--output-format", "stream-json"]])  # bin claude still ran

    def test_step0_f6_fails_without_its_own_launch(self) -> None:
        tm_cell = self.run_tm_cell()
        self.assertEqual(run_main(["cfgdir", str(tm_cell)])[0], 0)
        self.stub_tm(False)  # step 0's tm starts no claude, as in rehearsal 2
        self.run_step0()
        own = self.root / "out/claude-launch.jsonl"
        rc, _o, err = run_main(["cfgdir", str(self.root)])
        self.assertEqual((rc, "no claude launch recorded" in err), (5, True), err)
        borrowed = (tm_cell / "out/claude-launch.jsonl").read_text()
        for what, text in (
            ("tm cell record copied", borrowed),
            ("tm cell value under the s0 id", borrowed.replace('"tmw1b"', '"s0"')),
            ("only a non-print probe", json.dumps({"cell": "s0", "print_mode": False, "config_dir": None}) + "\n"),
        ):
            with self.subTest(what):
                own.write_text(text)
                rc, _o, err = run_main(["cfgdir", str(self.root)])
                self.assertEqual((rc, "FAIL F6 s0" in err), (5, True), err)


class PidNsTests(ClaudeCell):
    """#13697: F8 is read from the pid namespace each shim launch recorded; any unread or host launch fails."""

    WRAPPED, HOST = "pid:[4026537090]", "pid:[4026531836]"

    def ns_link(self, name: str, target: str | None) -> str:
        """A stand-in for /proc/self/ns/pid: a symlink to `target`, or a path that does not exist when None."""
        path = self.tmp / name
        if target is not None:
            os.symlink(target, path)
        return str(path)

    def setUp(self) -> None:
        super().setUp()
        host = self.ns_link("host-ns", self.HOST)
        self.enterContext(mock.patch.object(launch_cell.cl, "HOST_PIDNS", host))

    def shim_ns(self, target: str | None) -> None:
        self.enterContext(mock.patch.object(launch_cell.cl, "SHIM_PIDNS", self.ns_link(f"shim-ns-{target}", target)))

    def pidns(self, cell_dir: Path) -> tuple[int, str, str]:
        return run_main(["pidns", str(cell_dir)])

    def test_f8_wrapped_launches_pass_for_step0_and_tm_cell(self) -> None:
        self.shim_ns(self.WRAPPED)
        self.run_step0()
        tm_cell = self.run_tm_cell()
        for cell_dir in (self.root, tm_cell):
            with self.subTest(str(cell_dir)):
                rc, out, err = self.pidns(cell_dir)
                self.assertEqual(rc, 0, err)
                self.assertEqual(out.strip(), f"F8 pidns=wrapped launches=2 ns={self.WRAPPED} host_ns={self.HOST}")
        recs = [json.loads(x) for x in (self.root / "out/claude-launch.jsonl").read_text().splitlines()]
        self.assertEqual({(r["pidns"], r["pidns_error"]) for r in recs}, {(self.WRAPPED, None)})
        self.assertEqual(sorted(recs[0]), ["cell", "config_dir", "pidns", "pidns_error", "print_mode"])

    def test_f8_host_namespace_fails(self) -> None:
        self.shim_ns(self.HOST)
        self.run_step0()
        rc, _o, err = self.pidns(self.root)
        self.assertEqual((rc, "FAIL F8 s0: launch 1 ran in the host pid namespace" in err), (5, True), err)

    def test_f8_unread_namespace_is_recorded_and_fails(self) -> None:
        self.shim_ns(None)
        self.run_step0()
        recs = [json.loads(x) for x in (self.root / "out/claude-launch.jsonl").read_text().splitlines()]
        got = [(r["pidns"], r["pidns_error"].split(":")[0]) for r in recs]
        self.assertEqual(got, [(None, "FileNotFoundError")] * 2)
        rc, _o, err = self.pidns(self.root)
        self.assertEqual((rc, "FAIL F8 s0: launch 1 pid namespace not read (FileNotFoundError" in err), (5, True), err)

    def test_f8_missing_record_fails(self) -> None:
        self.stub_tm(False)
        self.run_step0()
        rc, _o, err = self.pidns(self.root)
        self.assertEqual((rc, "FAIL F8 s0: no claude launch recorded" in err), (5, True), err)

    def test_f8_foreign_or_partly_unread_record_fails(self) -> None:
        self.shim_ns(self.WRAPPED)
        self.run_step0()
        own = self.root / "out/claude-launch.jsonl"
        wrapped = {"cell": "s0", "print_mode": True, "config_dir": None, "pidns": self.WRAPPED, "pidns_error": None}
        for what, recs, want in (
            ("record of another cell", [{**wrapped, "cell": "tmw1b"}], "line 1 of"),
            ("one wrapped, one unread", [wrapped, {**wrapped, "pidns": None, "pidns_error": "x"}], "launch 2 pid"),
            ("record from before F8", [wrapped, {k: v for k, v in wrapped.items() if k[:5] != "pidns"}], "launch 2"),
        ):
            with self.subTest(what):
                own.write_text("".join(json.dumps(r) + "\n" for r in recs))
                rc, _o, err = self.pidns(self.root)
                self.assertEqual((rc, f"FAIL F8 s0: {want}" in err), (5, True), err)

    def test_f8_unreadable_host_namespace_fails(self) -> None:
        self.shim_ns(self.WRAPPED)
        self.run_step0()
        with mock.patch.object(launch_cell.cl, "HOST_PIDNS", self.ns_link("no-host-ns", None)):
            rc, _o, err = self.pidns(self.root)
        self.assertEqual((rc, "FAIL F8 s0: host pid namespace not read" in err), (5, True), err)


class RunRecordTests(Base):
    """#13697: a cell whose runner may have started keeps its record and never launches again."""

    def setUp(self) -> None:
        super().setUp()
        self.launches = self.tmp / "launches"
        self.cell_dir = self.root / "c2w1a"
        self.loop = self.cell_dir / "home/loop"  # a symlink loop is a read error (ELOOP), also for root

    def make(self, body: str = "") -> None:
        path = self.bin / "claude"
        path.write_text(
            f"#!{sys.executable}\nimport json, os, sys\nopen({str(self.launches)!r}, 'a').write('x')\n"
            f"print(json.dumps({{'result': '391'}}))\n{body}\n"
        )
        path.chmod(0o755)
        self.assertEqual(self.cell("c2", "a", "w1")[0], 0)

    def exec(self) -> tuple[int, str, str]:
        return run_main(["exec", str(self.cell_dir)])

    def assert_never_again(self) -> None:
        rc, _o, err = self.exec()
        self.assertEqual((rc, self.launches.read_text()), (2, "x"), err)
        self.assertIn("runs once", err)

    def record(self) -> dict:
        return json.loads((self.cell_dir / "out/run.json").read_text())

    def test_failed_after_scan_blocks_a_second_launch(self) -> None:
        self.make("os.symlink('loop', os.environ['HOME'] + '/loop')")
        self.assertEqual(self.exec()[0], 1)
        self.loop.unlink()  # the read error is gone, so only the run record stops a second launch
        self.assert_never_again()

    def test_failed_after_scan_keeps_the_run_record(self) -> None:
        self.make("os.symlink('loop', os.environ['HOME'] + '/loop')\nsys.exit(7)")
        self.assertEqual(self.exec()[0], 1)
        self.assertTrue((self.cell_dir / "out/run.json").is_file(), "no run record")
        run = self.record()
        self.assertEqual((run["rc"], run["key_prefix_before"]), (7, 0))
        self.assertGreaterEqual(run["end"], run["start"])
        self.assertTrue(run["after_scan"].startswith("failed: OSError"), run["after_scan"])
        self.assertNotIn("key_prefix_after", run)
        row = collect.cell_row(self.cell_dir)
        self.assertEqual((row["status"], row["wall_s"]), ("invalid", run["wall_s"]))
        self.loop.unlink()
        self.assertEqual(run_main(["final-scan", str(self.cell_dir)])[0], 0)
        (self.cell_dir / "home/late").write_text(FAKE_KEY)
        self.assertEqual(run_main(["final-scan", str(self.cell_dir)])[0], 4)

    def test_kill_during_the_run_or_the_after_scan_keeps_the_record(self) -> None:
        kill = "import signal; os.kill(os.getppid(), signal.SIGKILL)"
        in_scan = (
            "import os, signal, sys; sys.path.insert(0, sys.argv[1]); import launch_cell as lc; real = lc._report_scan\n"
            "lc._report_scan = lambda w, *r: os.kill(os.getpid(), signal.SIGKILL) if w == 'after' else real(w, *r)\n"
            "lc.main(['exec', sys.argv[2]])"
        )
        plain = "import sys; sys.path.insert(0, sys.argv[1]); import launch_cell as lc; lc.main(['exec', sys.argv[2]])"
        for code, body, ran in ((plain, kill, False), (in_scan, "", True)):
            with self.subTest(ran=ran):
                shutil.rmtree(self.cell_dir, True)
                self.launches.unlink(missing_ok=True)
                self.make(body)
                argv = [sys.executable, "-c", code, str(PKG), str(self.cell_dir)]
                proc = subprocess.run(argv, capture_output=True, check=False, timeout=30)
                self.assertEqual(proc.returncode, -signal.SIGKILL, proc.stderr)
                run = self.record()
                self.assertEqual((run["key_prefix_before"], run["after_scan"]), (0, "not finished"))
                self.assertIn("start", run)
                self.assertEqual(("end" in run, run.get("rc")), (ran, 0 if ran else None))
                self.assertEqual(collect.cell_row(self.cell_dir)["status"], "invalid")
                self.assert_never_again()

    def test_failed_before_scan_launches_nothing_and_may_run_again(self) -> None:
        self.make()
        self.loop.symlink_to("loop")
        self.assertEqual(self.exec()[0], 1)
        self.assertFalse(self.launches.exists() or (self.cell_dir / "out/run.json").exists())
        self.loop.unlink()
        self.assertEqual(self.exec()[0], 0)
        self.assertEqual((self.launches.read_text(), self.record()["after_scan"]), ("x", "ok"))


class DiffProofTests(Base):
    def pair(self, runner: str, wf: str) -> None:
        for arm in ("a", "b"):
            self.assertEqual(self.cell(runner, arm, wf)[0], 0)

    def test_only_tool_loading_differs_for_each_runner(self) -> None:
        for runner, wf in (("c2", "w2"), ("tc", "w3"), ("tm", "w4")):
            self.pair(runner, wf)
            clean, lines = diff_proof.prove(self.root, runner + wf)
            self.assertTrue(clean, "\n".join(lines))
            allowed = sc.TOOL_LOADING_FIELDS[runner]
            for ln in lines:
                if ln.startswith("allowed (tool loading)"):
                    where, _, key = ln.split()[3].partition(":")
                    self.assertTrue(where == "launch" or any(key.startswith(f) for f in allowed[where]), ln)
            self.assertIn("allowed (proxy input) file cfg/policy.toml: only in arm b", lines)
            self.assertTrue(any(ln.startswith("allowed (tool loading) launch:arm") for ln in lines))

    def test_permissions_or_model_difference_in_a_tool_loading_file_fails(self) -> None:
        self.pair("tm", "w4")
        settings_b = self.root / "tmw4b" / sc.TM_CONFIG / "settings.json"
        data = json.loads(settings_b.read_text())
        data["permissions"]["deny"] = []
        settings_b.write_text(json.dumps(data))
        clean, lines = diff_proof.prove(self.root, "tmw4")
        self.assertFalse(clean)
        self.assertTrue(any(ln.startswith("FAIL") and "settings.json:permissions.deny" in ln for ln in lines), lines)
        self.pair("c2", "w1")
        mcp_b = self.root / "c2w1b/cfg/mcp.json"
        mcp_b.write_text(json.dumps({**json.loads(mcp_b.read_text()), "model": "other/model"}))
        clean, lines = diff_proof.prove(self.root, "c2w1")
        self.assertFalse(clean)
        self.assertIn('FAIL cfg/mcp.json:model: a="<absent>" b="other/model"', lines)

    def test_injected_model_or_task_difference_fails_the_proof(self) -> None:
        self.pair("c2", "w2")
        launch_b = self.root / "c2w2b/out/launch.json"
        data = json.loads(launch_b.read_text())
        data["argv"][data["argv"].index("--model") + 1] = "other/model"
        data["model"] = "other/model"
        launch_b.write_text(json.dumps(data))
        clean, lines = diff_proof.prove(self.root, "c2w2")
        self.assertFalse(clean)
        self.assertTrue(any(ln.startswith("FAIL launch:argv") and "other/model" in ln for ln in lines))
        self.assertTrue(any(ln.startswith("FAIL launch:model") for ln in lines))
        self.pair("tm", "w1")
        task_b = self.root / "tmw1b/out/task.txt"
        task_b.write_text(task_b.read_text().replace("17", "18"))
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            rc = diff_proof.main(["--run-root", str(self.root), "tmw1"])
        self.assertEqual(rc, 1)
        clean, lines = diff_proof.prove(self.root, "tmw1")
        self.assertTrue(any(ln.startswith("FAIL out/task.txt:<text>") for ln in lines))

    def test_each_runner_records_and_passes_its_model(self) -> None:
        for runner in sc.RUNNERS:
            self.assertEqual(self.cell(runner, "a", "w1")[0], 0)
            launch = json.loads((self.root / f"{runner}w1a/out/launch.json").read_text())
            if runner == "tm":
                self.assertEqual(launch["model"], sc.TM_MODEL)
            else:
                flag = "--model" if runner == "c2" else "--pm-model"
                self.assertEqual(launch["argv"][launch["argv"].index(flag) + 1], launch["model"])

    def test_gap_pair_fails_the_proof(self) -> None:
        self.pair("tc", "w4")
        clean, lines = diff_proof.prove(self.root, "tcw4")
        self.assertFalse(clean)
        self.assertTrue(lines[0].startswith("FAIL gap in arm a"))


if __name__ == "__main__":
    unittest.main()
