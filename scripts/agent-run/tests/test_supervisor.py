"""The node program by itself: the sandbox's command line, the look, a hostile tree (#14589)."""

from __future__ import annotations

import contextlib
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "node"))

import supervisor  # noqa: E402

SPEC: supervisor.Spec = {"command": ["/opt/bin/agent"], "env": {"A": "1"}, "url_variable": "URL", "agent_exe": "",
                         "wall_s": 5, "silence_s": 5, "keep_s": 1, "cpus": 1, "mem": "1G"}


class SandboxTest(unittest.TestCase):
    def test_the_sandbox_gets_the_box_the_socket_and_the_system_programs_only(self) -> None:
        d = Path("/var/tmp/agent-run-x")
        words = supervisor.sandbox(d, SPEC, "/usr/bin/bwrap")
        options = words[:words.index("--")]
        binds = [(w, options[i + 1], options[i + 2]) for i, w in enumerate(options) if "bind" in w]
        self.assertEqual([b[1:] for b in binds if b[0] != "--ro-bind"], [(f"{d}/box", "/box")])
        self.assertEqual({b[1] for b in binds} - {f"{d}/box", "/usr"},
                         {f"{d}/agent", f"{d}/bridge.py", f"{d}/sock"} | {f"{d}/etc/{n}" for n in supervisor.ETC})
        for option in ("--unshare-all", "--clearenv", "--die-with-parent", "--new-session"):
            self.assertIn(option, options)
        self.assertNotIn("--share-net", options)
        names = [options[i + 1] for i, w in enumerate(options) if w == "--setenv"]
        self.assertEqual(names, ["HOME", "PATH", "TMPDIR", "LANG", "A"])


class FolderCase(unittest.TestCase):
    def setUp(self) -> None:
        self.top = Path(tempfile.mkdtemp(prefix="agent-run-t-", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.top, ignore_errors=True)
        self.d = self.top / "agent-run-r1"
        (self.top / "cgroup").mkdir()
        self.controllers, self.net = self.top / "cgroup/cgroup.controllers", self.top / "net_unix"
        self.controllers.touch()
        self.net.touch()
        for name, value in (("CGROUPS", self.top / "cgroup"), ("NET_UNIX", self.net)):
            patch = mock.patch.object(supervisor, name, value)
            patch.start()
            self.addCleanup(patch.stop)


class LookTest(FolderCase):
    def look(self) -> list[str]:
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            supervisor.look(self.d)
        left: list[str] = json.loads(out.getvalue())["left"]
        return left

    def test_the_look_names_each_kind_of_leftover(self) -> None:
        self.assertEqual(self.look(), [])
        self.d.mkdir()
        self.assertEqual(self.look(), ["folder"])
        self.d.rmdir()
        self.net.write_text(f"0: 1 {self.d}/sock/s\n")
        self.assertEqual(self.look(), ["tunnel socket"])
        self.net.write_text("")
        group = self.top / f"cgroup/user.slice/{self.d.name}.scope/inner"
        group.mkdir(parents=True)
        (group / "cgroup.procs").write_text("12\n")
        (group.parent / "cgroup.procs").write_text("")
        self.assertEqual(self.look(), ["agent processes"])
        (group / "cgroup.procs").write_text("")
        proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)", str(self.d)])
        try:
            self.assertEqual(self.look(), ["process"])
        finally:
            proc.kill()
            proc.wait()

    def test_a_look_that_cannot_see_is_an_error(self) -> None:
        self.net.unlink()
        self.assertRaises(OSError, self.look)
        self.net.touch()
        self.controllers.unlink()
        self.assertRaises(supervisor.CannotTell, self.look)


class PatchTest(FolderCase):
    def test_a_hostile_tree_runs_nothing_and_its_files_are_still_saved_and_removed(self) -> None:
        self.d.mkdir()
        (self.top / "src").mkdir()
        (self.top / "src/a.txt").write_text("old\n")
        subprocess.run(["tar", "-cf", str(self.d / "base.tar"), "-C", str(self.top / "src"), "."], check=True)
        supervisor.set_up(self.d)
        (self.d / "out").mkdir()
        work, trap = self.d / "box/work", self.top / "ran"
        (work / "a.txt").write_text("new\n")
        (work / "shut").mkdir()
        (work / "shut/b.txt").write_text("b\n")
        os.symlink("/etc/passwd", work / "link")
        (work / ".gitattributes").write_text("* filter=x diff=x\n")
        with open(work / ".git/config", "a", encoding="utf-8") as f:
            f.write(f'[core]\n\tfsmonitor = touch {trap}\n[filter "x"]\n\tclean = touch {trap}\n'
                    f'[diff "x"]\n\tcommand = touch {trap}\n\ttextconv = touch {trap}\n')
        (work / "shut/b.txt").chmod(0)
        (work / "shut").chmod(0)
        supervisor.save_patch(self.d)
        patch = (self.d / "out/patch.diff").read_text()
        for text in ("+new", "b/shut/b.txt", "new file mode 120000"):
            self.assertIn(text, patch)
        self.assertFalse(trap.exists(), "a command of the agent's own git settings ran outside the sandbox")
        (work / "shut").chmod(0)
        supervisor.delete(self.d)
        self.assertFalse(self.d.exists())

    def test_a_work_folder_that_became_a_link_is_not_followed(self) -> None:
        host = self.top / "host"
        host.mkdir()
        (host / "secret").write_text("private")
        (host / "secret").chmod(0)
        (self.d / "box").mkdir(parents=True)
        (self.d / "git").mkdir()
        (self.d / "out").mkdir()
        os.symlink(host, self.d / "box/work")
        supervisor.finish(self.d, "exited", "", 0, 1.0)
        node = json.loads((self.d / "out/node.json").read_text())
        self.assertIsNone(node["patch_sha256"])
        self.assertIn("link", node["detail"])
        self.assertEqual((host / "secret").stat().st_mode & 0o777, 0)

    def test_a_tree_that_may_still_change_is_not_read(self) -> None:
        (self.d / "git").mkdir(parents=True)
        (self.d / "out").mkdir()
        self.controllers.unlink()
        supervisor.finish(self.d, "exited", "", 0, 1.0)
        node = json.loads((self.d / "out/node.json").read_text())
        self.assertEqual((node["killed"], node["patch_sha256"]), (False, None))


if __name__ == "__main__":
    unittest.main()
