"""Tests for scripts/tool_study/launch_cell.py and diff_proof.py (#13697).

No runner starts: exec tests run a stub `claude` written into the test's temp
directory. Run: python3 -m unittest discover -s scripts/tool_study/tests -v
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import re
import shutil
import signal
import socket
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

PKG = Path(__file__).resolve().parent.parent
REPO = PKG.parent.parent
sys.path.insert(0, str(PKG))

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
    def stub(self, body: str) -> None:
        path = self.bin / "claude"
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
        real_scandir, real_read = os.scandir, Path.read_bytes

        def scandir(path: str) -> object:  # d goes after its parent was listed
            if Path(path) == self.root / "d":
                os.rmdir(path)
            return real_scandir(path)

        def read_bytes(path: Path) -> bytes:  # gone goes between the type check and the read
            if path.name == "gone":
                path.unlink()
            return real_read(path)

        (self.root / "gone").write_text("x")
        with mock.patch("os.scandir", scandir), mock.patch.object(Path, "read_bytes", read_bytes):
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
