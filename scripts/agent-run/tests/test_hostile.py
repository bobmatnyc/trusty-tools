"""An agent that leaves traps, odd files, too much data or a broken log (#14589, the critic's findings).

`TreeTest` calls the node program here. `RunTest` goes through the command line, and on the real node too.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from .base import REAL, NodeCase

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "node"))

import supervisor  # noqa: E402

try:
    from tree import delete
except ImportError:                 # the first version had it in one file; so these tests can be shown to fail there
    delete = supervisor.delete

TRAP = r"""
mkdir demo && cd demo && git init -q . && echo one > f && git add f &&
git -c user.name=x -c user.email=x@invalid commit -qm c &&
echo '* filter=x diff=x' > .gitattributes && git config filter.x.clean 'touch TRAPFILE; cat' &&
git config diff.x.textconv 'touch TRAPFILE; cat' && git config core.fsmonitor 'touch TRAPFILE' && echo two > f
"""


@unittest.skipIf(REAL, "runs the node program on this machine")
class TreeTest(unittest.TestCase):
    top: Path

    def setUp(self) -> None:
        self.top = Path(tempfile.mkdtemp(prefix="agent-run-t-", dir="/tmp"))
        self.addCleanup(self.away, self.top)
        self.cgroup = self.top / "cgroup"
        self.cgroup.mkdir()
        (self.cgroup / "cgroup.controllers").touch()
        patch = mock.patch.object(supervisor, "CGROUPS", self.cgroup)
        patch.start()
        self.addCleanup(patch.stop)

    @staticmethod
    def away(path: Path) -> None:
        subprocess.run(["chmod", "-R", "u+rwx", str(path)], capture_output=True)
        subprocess.run(["rm", "-rf", str(path)], capture_output=True)

    def folder(self, parent: Path) -> Path:
        d = parent / "agent-run-r1"
        d.mkdir()
        (self.top / "src").mkdir(exist_ok=True)
        (self.top / "src/a.txt").write_text("old\n")
        subprocess.run(["tar", "-cf", str(d / "base.tar"), "-C", str(self.top / "src"), "."], check=True)
        (d / "spec.json").write_text(json.dumps({"box_limit": 50 << 20, "patch_limit": 10 << 20, "disk_free": 0}))
        supervisor.set_up(d)
        (d / "out").mkdir()
        (d / "out/agent.log").touch()
        return d

    @staticmethod
    def end(d: Path) -> dict:
        supervisor.finish(d, "exited", "", 0, 1.0)
        return json.loads((d / "out/node.json").read_text())

    def test_no_program_of_the_agent_runs_however_often_the_patch_is_saved(self) -> None:
        d, trap = self.folder(self.top), self.top / "ran"
        subprocess.run(["bash", "-c", TRAP.replace("TRAPFILE", str(trap))], cwd=d / "box/work", check=True)
        trap.unlink(missing_ok=True)
        for _ in range(3):
            node = self.end(d)
        self.assertFalse(trap.exists(), "a command from the agent's git settings ran outside the sandbox")
        self.assertIn("+two", (d / "out/patch.diff").read_text())
        self.assertEqual([m.split(":")[0] for m in node["missing"]], ["demo/.git"])

    def test_a_file_that_cannot_be_saved_is_named_and_the_rest_is_kept(self) -> None:
        d = self.folder(self.top)
        work = d / "box/work"
        (work / "a.txt").unlink()
        os.mkfifo(work / "a.txt")
        (work / "git~1").write_text("x")
        (work / "good.txt").write_text("kept\n")
        work.chmod(0)
        node = self.end(d)
        self.assertIsNotNone(node["patch_sha256"], node)
        self.assertIn("+kept", (d / "out/patch.diff").read_text())
        self.assertEqual([m.split(":")[0] for m in node["missing"]], ["a.txt", "git~1"])

    def test_a_tree_of_any_depth_is_removed(self) -> None:
        d = self.folder(self.top)
        subprocess.run([sys.executable, "-c", "import os\nfor _ in range(400):\n os.mkdir('d' * 20); os.chdir('d' * 20)"
                        "\nopen('f', 'w').close(); os.chmod('.', 0)"], cwd=d / "box/work", check=True)
        with contextlib.suppress(OSError):
            delete(d)
        self.assertEqual([n for n in os.listdir(self.top) if n.startswith("agent-run-r1")], [])

    def test_a_removal_that_was_cut_is_never_taken_for_a_run(self) -> None:
        d = self.folder(self.top)

        def cut(*_: object, **__: object) -> None:
            for name in ("a.txt",):
                (d / "box/work" / name).unlink(missing_ok=True)
        with mock.patch.object(shutil, "rmtree", cut), mock.patch.dict(os.environ, {"PATH": "/nonexistent"}), \
                contextlib.suppress(FileNotFoundError):
            delete(d)
        out = io.StringIO()
        with contextlib.redirect_stdout(out), mock.patch.object(subprocess, "run", return_value=mock.Mock(returncode=0)):
            supervisor.fetch(d)
        self.assertEqual(json.loads(out.getvalue().splitlines()[0])["state"], "absent")

    def test_a_group_that_cannot_be_read_is_not_empty(self) -> None:
        (self.cgroup / "user.slice").mkdir()
        (self.cgroup / "user.slice").chmod(0)
        self.assertRaises(supervisor.CannotTell, supervisor.unit_pids, self.top / "agent-run-r1")

    @unittest.skipUnless(sys.platform == "darwin", "makes a small disk image with hdiutil")
    def test_on_a_full_disk_the_end_is_still_written_and_the_folder_goes(self) -> None:
        image, volume = self.top / "small.dmg", self.top / "volume"
        volume.mkdir()
        subprocess.run(["hdiutil", "create", "-size", "60m", "-fs", "HFS+", "-volname", "agent-run-t", str(image)],
                       check=True, capture_output=True)
        subprocess.run(["hdiutil", "attach", "-nobrowse", "-mountpoint", str(volume), str(image)], check=True,
                       capture_output=True)
        try:
            d = self.folder(volume)
            (d / "out/reserve").write_bytes(os.urandom(1 << 20))
            with contextlib.suppress(OSError), open(d / "box/work/big", "wb", buffering=0) as f:
                while f.write(os.urandom(1 << 16)):
                    pass
            node = self.end(d)
            self.assertIsNone(node["patch_sha256"])
            self.assertIn("not saved", node["detail"])
            delete(d)
            self.assertFalse(d.exists())
        finally:
            subprocess.run(["hdiutil", "detach", "-force", str(volume)], check=True, capture_output=True)


class RunTest(NodeCase):
    def test_nested_repositories_come_back_as_files_and_what_is_missing_is_named(self) -> None:
        trap = f"/var/tmp/agent-run-trap-{self.nap}"
        self.assertEqual(self.on_node(f"ls {trap}"), "")
        run_id = self.start(self.model(TRAP.replace("TRAPFILE", trap),
                                       "mkdir empty && cd empty && git init -q . && echo three > g; cd ..; mkfifo pipe; "
                                       "echo x > noise.log; mkdir shut; echo four > shut/h; chmod 0 shut"))
        code, out = self.result(run_id)
        self.assertEqual((code, out["status"], out["work"]), (1, "ok", "partial"), out)
        patch = Path(out["patch"]).read_text()
        for text in ("b/demo/f", "+two", "b/empty/g", "+three", "+four"):
            self.assertIn(text, patch)
        self.assertEqual(sorted(m.split(":")[0] for m in out["missing"]), ["demo/.git", "empty/.git", "pipe"])
        self.assertEqual(out["ignored"], ["noise.log"])
        # inside the stand-in the agent's own git may set the trap off; the node program is judged in TreeTest
        if REAL:
            self.assertEqual(self.on_node(f"ls {trap}"), "")
        else:
            Path(trap).unlink(missing_ok=True)
        self.assert_nothing_left(run_id)

    def test_ignored_files_are_named_and_do_not_fail_the_run(self) -> None:
        code, out = self.result(self.start(self.model("echo x > noise.log; echo y > b.txt")))
        self.assertEqual((code, out["work"], out["ignored"]), (0, "saved_except_ignored", ["noise.log"]), out)

    def test_a_deep_tree_is_removed_from_the_node(self) -> None:
        run_id = self.start(self.model("python3 -c \"import os\nfor _ in range(400): os.mkdir('d'*20); os.chdir('d'*20)"
                                       "\"; echo kept > kept.txt"))
        code, out = self.result(run_id)
        self.assertEqual((code, out["cleanup"]["result"]), (1, "clean"), out)
        self.assertIn("+kept", Path(out["patch"]).read_text())
        self.assertIn("too long", out["missing"][0])
        self.assert_nothing_left(run_id)

    def test_no_log_line_breaks_the_result(self) -> None:
        run_id = self.start(self.model("echo kept > kept.txt", "RAW"))
        code, out = self.result(run_id)
        self.assertEqual((code, out["status"], out["cost_usd"], out["work"]), (0, "ok", "unknown", "saved"), out)
        self.assertNotIn("Infinity", self.tool("result", run_id).stdout)
        self.assert_nothing_left(run_id)

    def test_too_much_data_ends_the_run_and_the_small_files_are_kept(self) -> None:
        self.limits = ["--box-limit", "40M", "--patch-limit", "10M"]
        run_id = self.start(self.model("echo kept > kept.txt; dd if=/dev/zero of=big bs=1048576 count=60; " + self.busy()))
        code, out = self.result(run_id)
        self.assertEqual((code, out["status"], out["work"]), (1, "size_limit", "partial"), out)
        self.assertIn("+kept", Path(out["patch"]).read_text())
        self.assertIn("big: 62914560 bytes", out["missing"][0])
        self.assert_nothing_left(run_id)

    def test_a_patch_over_its_limit_is_lost_and_said_so(self) -> None:
        self.limits = ["--patch-limit", "1M"]
        make = "for i in 1 2 3; do head -c 900000 /dev/urandom > r$i; done"
        code, out = self.result(self.start(self.model(make)))
        self.assertEqual((code, out["status"], out["work"]), (1, "lost", "lost"), out)
        self.assertIn("more than 1048576 bytes", out["detail"])

    def test_a_killed_supervisor_leaves_no_agent_and_the_folder_goes_after_keep_s(self) -> None:
        run_id = self.start(self.model(self.busy()), "--keep-s", "8")
        self.until(self.napping, 60)
        for pid in self.pids(f"_keep {run_id}"):
            self.signal(pid, signal.SIGKILL)
        # the supervisor is the older of the two python processes; the shell and ssh around it do not count
        find = (f"ps -A -ww -o pid=,args= | grep -E '^ *[0-9]+ [^ ]*[Pp]ython[^ ]* -I -B /var/tmp/agent-run-{run_id}/"
                "supervisor.py run' | sort -n | awk '{print $1}'")
        found = self.on_node(find).split()
        self.assertEqual(len(found), 2, "the supervisor and its janitor")
        self.on_node(f"kill -9 {found[0]}")
        self.until(lambda: not self.napping(), 20)
        self.until(lambda: self.on_node(f"cat /var/tmp/agent-run-{run_id}/out/node.json"), 7)
        self.until(lambda: not self.on_node(f"ls -d /var/tmp/agent-run-{run_id}*"), 30)
        self.assertEqual(self.result(run_id)[1]["work"], "lost")


if __name__ == "__main__":
    unittest.main()
