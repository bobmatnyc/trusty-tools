"""Tests for the platform app dirs and the per-assistant layout (#12453).

Why: the Mac deploy runs with no ``--run-dir``; derived files must land in the
platform's per-user app dir, one root per assistant, with shared state beside
them under a reserved name, and never in an assistant home.
What: every test points ``HOME`` and the XDG variables at a temp dir and
patches ``sys.platform``; the user's real app dirs are never touched.

Run: ``python3 -m unittest -v test_app_dirs`` from this directory.
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
import threading
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import app_dirs  # noqa: E402
import assistants  # noqa: E402
import server  # noqa: E402
from tool_ledger import ToolLedger  # noqa: E402

server.ChatHandler.log_message = lambda *_args: None  # keep test output to results


class TempHome(unittest.TestCase):
    """A temp ``HOME`` with no XDG variables, patched into ``os.environ``."""

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="ta-app-dirs-")
        self.home = Path(self._tmp.name) / "home"
        self.home.mkdir()
        env = {"HOME": str(self.home), "PATH": os.environ.get("PATH", "")}
        patcher = mock.patch.dict(os.environ, env, clear=True)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.addCleanup(self._tmp.cleanup)


class DefaultLayoutTests(TempHome):
    def test_macos_uses_application_support(self) -> None:
        got = app_dirs.default_layout("darwin")
        root = self.home / "Library" / "Application Support" / "trusty-assistants"
        self.assertEqual((got.data, got.state, got.shared), (root, root, root / "_shared"))

    def test_linux_defaults_to_local_state_and_share(self) -> None:
        got = app_dirs.default_layout("linux")
        self.assertEqual(got.state, self.home / ".local" / "state" / "trusty-assistants")
        self.assertEqual(got.data, self.home / ".local" / "share" / "trusty-assistants")
        self.assertEqual(got.shared, got.state / "_shared")

    def test_linux_follows_absolute_xdg_vars_and_ignores_relative_ones(self) -> None:
        env = {"HOME": str(self.home), "XDG_STATE_HOME": "/srv/st", "XDG_DATA_HOME": "rel/data"}
        got = app_dirs.default_layout("linux", env)
        self.assertEqual(got.state, Path("/srv/st/trusty-assistants"))
        self.assertEqual(got.data, self.home / ".local" / "share" / "trusty-assistants")

    def test_other_platform_is_a_clear_error(self) -> None:
        with self.assertRaisesRegex(app_dirs.AppDirsError, "win32.*--run-dir"):
            app_dirs.default_layout("win32")

    def test_reads_sys_platform_by_default(self) -> None:
        with mock.patch.object(sys, "platform", "linux"):
            self.assertEqual(app_dirs.default_layout().data, self.home / ".local" / "share" / "trusty-assistants")

    def test_refuses_a_layout_inside_the_assistant_homes(self) -> None:
        layout = app_dirs.default_layout("darwin")
        with self.assertRaises(app_dirs.AppDirsError):
            layout.check_outside(self.home / "Library")
        layout.check_outside(self.home / "assistants")  # a sibling is fine


class PlanTests(TempHome):
    LEGACY = Path("/Users/someone/repo/.run/ledger.jsonl")

    def test_run_dir_keeps_the_old_layout(self) -> None:
        got = app_dirs.plan(Path("/tmp/run"), None, None, self.LEGACY, "win32")
        self.assertEqual(got, app_dirs.Plan(Path("/tmp/run"), self.LEGACY, None, None))

    def test_no_run_dir_uses_per_assistant_ledgers_and_a_shared_pid_file(self) -> None:
        got = app_dirs.plan(None, None, None, self.LEGACY, "linux")
        state = self.home / ".local" / "state" / "trusty-assistants"
        self.assertEqual(got.run_dir, self.home / ".local" / "share" / "trusty-assistants")
        self.assertEqual((got.ledger, got.ledger_root), (None, state))
        self.assertEqual(got.pid_file, state / "_shared" / "server.pid")


class ReservedNameTests(unittest.TestCase):
    def test_shared_name_is_never_an_assistant_id(self) -> None:
        with self.assertRaisesRegex(ValueError, "reserved"):
            app_dirs.check_assistant_id("_shared")
        with self.assertRaises(ValueError):
            assistants.Assistant("_shared", "x", "y", Path("/tmp"))
        with self.assertRaises(ValueError):
            server.make_server(port=0, allow=["_shared"])
        self.assertEqual(app_dirs.check_assistant_id("assistant-b"), "assistant-b")


class LedgerSplitTests(unittest.TestCase):
    def test_entries_go_to_their_own_assistants_file_and_reads_see_all(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            ledger = ToolLedger(root=Path(tmp))
            ledger.record({"turn_id": "t1", "assistant": "assistant-a", "seq": 0})
            ledger.record({"turn_id": "t2", "assistant": "assistant-b", "seq": 0})
            ledger.record({"turn_id": "t1", "assistant": "assistant-a", "seq": 1})
            lines = (Path(tmp) / "assistant-a" / "ledger.jsonl").read_text().splitlines()
            self.assertEqual([json.loads(x)["turn_id"] for x in lines], ["t1", "t1"])
            other = (Path(tmp) / "assistant-b" / "ledger.jsonl").read_text().splitlines()
            self.assertEqual(len(other), 1)
            self.assertEqual([e["seq"] for e in ledger.for_turn("t1")], [0, 1])
            with self.assertRaises(ValueError):
                ledger.record({"turn_id": "t3", "assistant": "_shared"})


class ServerLayoutTests(TempHome):
    """``server.build`` / ``server.main`` with no ``--run-dir`` on a patched platform."""

    def build(self, platform: str, *argv: str) -> server.ChatServer:
        with mock.patch.object(sys, "platform", platform):
            srv, _pid = server.build(["--port", "0", "--delay", "0", *argv])
        self.addCleanup(srv.server_close)
        return srv

    def test_macos_puts_each_assistant_under_its_own_root(self) -> None:
        srv = self.build("darwin")
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self.addCleanup(srv.shutdown)
        base = f"http://127.0.0.1:{srv.server_address[1]}"
        req = urllib.request.Request(base + "/api/assistants/mock-b/chat/attach?name=a.txt", data=b"abc", method="POST",
                                     headers={"Origin": base})  # #13159: the page's Origin
        urllib.request.urlopen(req, timeout=10).close()
        body = json.dumps({"text": "hi"}).encode()
        req = urllib.request.Request(base + "/api/assistants/mock-a/chat/turn", data=body, method="POST",
                                     headers={"Content-Type": "application/json", "Origin": base})
        with urllib.request.urlopen(req, timeout=10) as resp:
            turn_id = json.loads(resp.read())["turn_id"]
        urllib.request.urlopen(f"{base}/api/assistants/mock-a/chat/stream/{turn_id}", timeout=30).read()
        root = self.home / "Library" / "Application Support" / "trusty-assistants"
        self.assertEqual(len(list((root / "mock-b" / "attachments").iterdir())), 1)
        entries = [json.loads(x) for x in (root / "mock-a" / "ledger.jsonl").read_text().splitlines()]
        self.assertTrue(entries)
        self.assertEqual({e["assistant"] for e in entries}, {"mock-a"})
        self.assertFalse((root / "mock-b" / "ledger.jsonl").exists())
        self.assertEqual(sorted(p.name for p in root.iterdir()), ["mock-a", "mock-b"])

    def test_linux_splits_state_from_data(self) -> None:
        srv = self.build("linux")
        self.assertEqual(srv.assistants.run_dir, self.home / ".local" / "share" / "trusty-assistants")
        self.assertEqual(srv.ledger.file_for("mock-a"),
                         self.home / ".local" / "state" / "trusty-assistants" / "mock-a" / "ledger.jsonl")

    def test_other_platform_without_run_dir_exits_with_the_error(self) -> None:
        with mock.patch.object(sys, "platform", "win32"), mock.patch("sys.stderr"):
            with self.assertRaises(SystemExit):
                server.build(["--port", "0"])

    def test_run_dir_keeps_the_old_layout_on_any_platform(self) -> None:
        run = self.home / "run"
        srv = self.build("win32", "--run-dir", str(run))
        self.assertEqual(srv.assistants.run_dir, run)
        self.assertEqual(srv.ledger.file_for("mock-a"), server.HERE / ".run" / "ledger.jsonl")

    def test_main_writes_the_pid_file_in_shared_and_removes_it(self) -> None:
        pid = self.home / "Library" / "Application Support" / "trusty-assistants" / "_shared" / "server.pid"
        seen: list[str] = []

        def serve(_srv: server.ChatServer) -> None:
            seen.append(pid.read_text().strip())
            raise KeyboardInterrupt

        with mock.patch.object(sys, "platform", "darwin"), mock.patch.object(server.ChatServer, "serve_forever", serve), \
                mock.patch("sys.stdout"):
            self.assertEqual(server.main(["--port", "0"]), 0)
        self.assertEqual(seen, [str(os.getpid())])
        self.assertFalse(pid.exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)
