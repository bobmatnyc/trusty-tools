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
import threading
import time
import unittest
from collections.abc import Iterator
from pathlib import Path
from unittest import mock

from agent_run import settle

from .base import REAL, NodeCase

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "node"))

import supervisor  # noqa: E402

import tree  # noqa: E402
from tree import delete  # noqa: E402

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

    @contextlib.contextmanager
    def volume(self) -> Iterator[Path]:
        """A disk of 60 MB of our own."""
        top = Path(tempfile.mkdtemp(dir=self.top))
        image, volume = top / "small.dmg", top / "volume"
        volume.mkdir()
        subprocess.run(["hdiutil", "create", "-size", "60m", "-fs", "APFS", "-volname", "agent-run-t", str(image)],
                       check=True, capture_output=True)
        subprocess.run(["hdiutil", "attach", "-nobrowse", "-mountpoint", str(volume), str(image)], check=True,
                       capture_output=True)
        try:
            yield volume
        finally:
            subprocess.run(["hdiutil", "detach", "-force", str(volume)], check=True, capture_output=True)
            image.unlink()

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

    def test_no_name_loses_the_whole_patch(self) -> None:
        d = self.folder(self.top)
        work = d / "box/work"
        for name in (":(bad)x", ":!x", ":^y", "good.txt"):
            (work / name).write_text("kept\n")
        links = [".gitmodules", ".gitmodules ", ".GitModules", "gitmod~1", "GI7EBA~1", "gi7eba~1", "x\\.gitmodules"]
        (work / "sub").mkdir()
        for i, name in enumerate(links):
            (work / "sub" / f"d{i}").mkdir()
            os.symlink("a.txt", work / "sub" / f"d{i}" / name)
        node = self.end(d)
        self.assertIsNotNone(node["patch_sha256"], node)
        patch = (d / "out/patch.diff").read_text()
        for name in ("b/:(bad)x", "b/:!x", "b/:^y", "b/good.txt"):
            self.assertIn(name, patch)
        self.assertEqual([m.rsplit(": ", 1)[0] for m in node["missing"]],
                         [f"sub/d{i}/{n}" for i, n in reversed(list(enumerate(links)))])

    def least_free(self, volume: Path, d: Path) -> tuple[dict, int]:
        """End the run while another thread notes the least free space of the volume."""
        least, stop = [1 << 60], threading.Event()

        def note() -> None:
            while not stop.is_set():
                s = os.statvfs(volume)
                least[0] = min(least[0], s.f_bavail * s.f_frsize)
                time.sleep(0.001)
        thread = threading.Thread(target=note)
        thread.start()
        try:
            return self.end(d), least[0]
        finally:
            stop.set()
            thread.join()

    @unittest.skipUnless(sys.platform == "darwin", "makes a small disk image with hdiutil")
    def test_the_save_step_stays_above_the_free_disk_limit(self) -> None:
        keep_free = 30 << 20
        for kind in ("ignore files", "sparse files", "many bytes"):
            with self.subTest(kind), self.volume() as volume:
                d = self.folder(volume)
                spec = json.loads((d / "spec.json").read_text())
                (d / "spec.json").write_text(json.dumps({**spec, "patch_limit": 2 << 20, "disk_free": keep_free}))
                for i in range(100 if kind == "ignore files" else 20):
                    sub = d / f"box/work/s{i}"
                    sub.mkdir()
                    with open(sub / (".gitignore" if kind == "ignore files" else "data"), "wb") as f:
                        if kind == "many bytes":
                            f.write(os.urandom(1 << 20))
                        f.truncate(1 << 20)
                node, least = self.least_free(volume, d)
                self.assertGreater(least, keep_free - (1 << 20), node["detail"])
                self.assertIn("the patch was not saved: ", node["detail"])
                self.assertFalse((d / "save").exists())
                delete(d)
                self.assertFalse(d.exists())

    def test_a_save_stops_when_the_disk_falls_below_the_limit_and_leaves_nothing(self) -> None:
        d = self.folder(self.top)
        (d / "box/work/data").write_bytes(os.urandom(5 << 20))
        real, calls = tree.Budget.check, [0]

        def check(budget: tree.Budget, where: Path, planned: int = 0) -> None:
            calls[0] += 1
            real(budget._replace(disk_free=1 << 60) if calls[0] == 5 else budget, where, planned)
        with mock.patch.object(tree.Budget, "check", check):
            node = self.end(d)
        self.assertEqual(calls[0], 5, "the save went on")
        self.assertIsNone(node["patch_sha256"])
        self.assertIn("must keep", node["detail"])
        self.assertEqual(sorted(os.listdir(d / "out")), ["agent.log", "node.json"])
        self.assertFalse((d / "save").exists())

    def test_the_lists_of_git_take_no_more_than_was_planned(self) -> None:
        d = self.folder(self.top)
        for i in range(400):                    # many short paths, and folders with one file far down
            deep = d / f"box/work/{i:03}" / "/".join("abcdefgh")
            deep.mkdir(parents=True)
            (deep / f"f{i}").write_text(f"{i:04}")   # each its own object
            (d / f"box/work/{i:03}/g").write_text(f"g{i:03}")
            os.symlink(f"l{i:03}", d / f"box/work/{i:03}/gitmod~1")     # refused: git writes its name to its messages
        entries = tree.walk(d / "box/work", [])
        with mock.patch.object(tree, "write_patch", return_value="") as last, \
                mock.patch.object(shutil, "rmtree", lambda *_, **__: None):
            tree.save(d / "git", d / "box/work", d / "out/patch.diff", tree.Budget(1 << 20, 0))
        self.assertTrue(last.called)
        used = sum(p.stat().st_size for p in (d / "save").rglob("*") if p.is_file())
        self.assertGreater(used, 100_000)
        self.assertLess(used, tree.lists_size(entries) - tree.BLOCK)
        self.assertLess(tree.lists_size(entries) - tree.BLOCK, 3 * used, "the plan is far too high")

    def test_the_most_a_save_can_write_is_the_number_in_the_readme(self) -> None:
        rest = tree.IGNORE_LIMIT + 2 * tree.MAX_NAMES + tree.PER_ENTRY * tree.MAX_ENTRIES + tree.BLOCK
        self.assertLessEqual(rest, 256 << 20)
        self.assertEqual((tree.TREE_FACTOR + 1) * 64 + 256, 576)
        self.assertIn("576 MiB", (Path(__file__).parent.parent / "README.md").read_text())

    def test_too_many_ignore_rules_are_not_applied_and_named(self) -> None:
        d = self.folder(self.top)
        for i in range(20):
            (d / f"box/work/s{i:02}").mkdir()
            with open(d / f"box/work/s{i:02}/.gitignore", "wb") as f:
                f.write(b"*.log\n")
                f.truncate(1 << 20)
            (d / f"box/work/s{i:02}/x.log").write_text("x\n")
        node = self.end(d)
        self.assertIsNotNone(node["patch_sha256"], node)
        self.assertGreater(node["missing_count"], 0)
        self.assertIn("ignore rules were not applied", node["missing"][0])
        self.assertEqual(node["missing_count"] + node["ignored_count"], 20)

    def test_the_answer_of_the_node_fits_the_limit_of_the_caller(self) -> None:
        """Whatever lies in out/, also a log that still grows, `send` sends no more than the caller takes."""
        d = self.folder(self.top)
        with mock.patch.object(supervisor, "LOG_LIMIT", 1 << 20):
            for name, size in (("agent.log", 9 << 20), ("patch.diff", 30 << 20), ("node.json", 5 << 20)):
                with open(d / "out" / name, "wb") as f:
                    f.write(os.urandom(size))
            code = (f"import sys; sys.path.insert(0, {str(Path(supervisor.__file__).parent)!r}); import supervisor; "
                    f"supervisor.LOG_LIMIT = 1 << 20; from pathlib import Path; "
                    f"supervisor.send(Path({str(d / 'out')!r}), 10 << 20)")
            sent = len(subprocess.run([sys.executable, "-c", code], capture_output=True, check=True).stdout)
        self.assertLess(sent, (10 << 20) + (1 << 20) + settle.RECORD + (1 << 20))
        self.assertLessEqual(supervisor.LOG_LIMIT + settle.RECORD + (1 << 20), settle.OVERHEAD)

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
        with self.volume() as volume:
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

    def test_a_burst_of_output_is_cut_and_the_work_arrives(self) -> None:
        run_id = self.start(self.model("echo kept > kept.txt", "BURST"))
        code, out = self.result(run_id)
        self.assertEqual((code, out["status"], out["work"]), (1, "size_limit", "saved"), out)
        self.assertIn("+kept", Path(out["patch"]).read_text())
        self.assertIn("log was cut", out["detail"])
        self.assertLessEqual(Path(out["log"]).stat().st_size, supervisor.LOG_LIMIT)
        with open(out["log"], "rb") as f:
            self.assertIn(b"bytes were cut", f.readline(200))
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
        # a dead keeper ends the supervisor and a live one fetches the work: stop it until the supervisor is dead
        keepers = self.pids(f"_keep {run_id}")
        self.assertTrue(keepers, "the keeper is gone already")
        for pid in keepers:
            self.signal(pid, signal.SIGSTOP)
        # the supervisor is the older of the two python processes; the shell and ssh around it do not count
        find = (f"ps -A -ww -o pid=,args= | grep -E '^ *[0-9]+ [^ ]*[Pp]ython[^ ]* -I -B /var/tmp/agent-run-{run_id}/"
                "supervisor.py run' | sort -n | awk '{print $1}'")
        found = self.on_node(find).split()
        self.assertEqual(len(found), 2, "the supervisor and its janitor")
        # the supervisor kills the agent first when it ends by itself: while the agent lives, it has not begun to end
        killed = self.on_node(f"ps -A -o args= | grep -Fx 'sleep {self.nap}' >&2 && kill -9 {found[0]} && echo killed")
        self.assertEqual(killed.strip(), "killed", "the supervisor ended before the test killed it")
        for pid in keepers:
            self.signal(pid, signal.SIGKILL)
        self.until(lambda: not self.napping(), 20)
        self.until(lambda: self.on_node(f"cat /var/tmp/agent-run-{run_id}/out/node.json"), 7)
        self.until(lambda: not self.on_node(f"ls -d /var/tmp/agent-run-{run_id}*"), 30)
        self.assertEqual(self.result(run_id)[1]["work"], "lost")


if __name__ == "__main__":
    unittest.main()
