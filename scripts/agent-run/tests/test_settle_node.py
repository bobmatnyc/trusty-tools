"""The end of a run on the node when files of the run are missing or broken, or the disk is full (#14589, last repair).

Three commands of the node program settle a run without its supervisor: `fetch`, `remove` and the janitor's `salvage`.
"""

from __future__ import annotations

import errno
import hashlib
import io
import json
import os
import subprocess
import sys
import tarfile
import time
import unittest
from pathlib import Path
from unittest import mock

from agent_run.direct import node_program

from . import test_hostile
from .base import REAL
from .test_hostile import supervisor, tree

# A link with one of these names cannot be in git. Python cannot name them all; git decides.
BAD_LINKS = [".gitmodules", ".GITMODULES", ".GitModules", ".gitmodules ", ".gitmodules.", ".GITMODULES . .",
             ".gitmodules:stream", ".gitmodules::$DATA", ".gitmodules .:x", "gitmod~1", "GITMOD~4", "gitmod~2 .", "gitmod~3:x",
             "gi7eba~1", "GI7EBA~9", "gi7eb~10", "GI7E~100", "gi7e~100", "gi7~1000", "gi~10000", "g~100000", "~1000000",
             "~1000000 .", "gi7eb~10:x", "x\\.gitmodules", "x\\gitmod~1", "x\\~1000000",
             ".git\u200cmodules", "\ufeff.gitmodules", ".GIT\u202eMODULES", ".gitmodules\u206a"]
GOOD_LINKS = [".gitattributes", ".GitAttributes", ".gitattributes.", ".gitattributes:s", "gitatt~1", "gi7d29~1",
              ".gitignore", ".GITIGNORE ", "gitign~1", "gi250a~1", ".mailmap", ".mailmap .", "mailma~1", "maba30~1",
              ".gitmodulesx", "gitmodules", "gitmod~5", "gitmod~0", "gi7eba", "foo~1", "a~1", "~", "~1", "gitmod~1\\y", "x\\y", ":x", "z"]
REAL_WRITE_END = getattr(supervisor, "write_end")


@unittest.skipIf(REAL, "runs the node program on this machine")
class BrokenFolderTest(unittest.TestCase):
    # The class itself is not imported by name: unittest would run its tests a second time from here.
    setUp = test_hostile.TreeTest.setUp
    away = staticmethod(test_hostile.TreeTest.away)
    folder = test_hostile.TreeTest.folder
    end = staticmethod(test_hostile.TreeTest.end)

    def verb(self, verb: str, d: Path) -> subprocess.CompletedProcess[bytes]:
        """The program as ssh starts it, with the folder check opened for our own folder."""
        text = node_program().decode().replace("FOLDER.fullmatch(str(d))", "True")
        net = self.top / "net_unix"
        net.touch()
        env = {**os.environ, "AGENT_RUN_CGROUP_ROOT": str(self.cgroup), "AGENT_RUN_NET_UNIX": str(net)}
        return subprocess.run([sys.executable, "-I", "-", verb, str(d)], input=text.encode(), env=env,
                              capture_output=True, timeout=60)

    def fetched(self, d: Path) -> tuple[dict, bytes]:
        """node.json and the patch as the caller gets them."""
        done = self.verb("fetch", d)
        self.assertEqual(done.returncode, 0, done.stderr.decode())
        head, _, body = done.stdout.partition(b"\n")
        self.assertEqual(json.loads(head), {"state": "done"})
        with tarfile.open(fileobj=io.BytesIO(body)) as tar:
            files = {m.name: f.read() for m in tar if (f := tar.extractfile(m))}
        self.assertIn("agent.log", files)
        return json.loads(files["node.json"]), files.get("patch.diff", b"")

    def test_an_upload_that_was_cut_is_settled_and_removed(self) -> None:
        for spec in (None, "", '{"command": ["/opt', "[]", "{}", '{"patch_limit": "64M", "disk_free": 0}',
                     '{"patch_limit": -1, "disk_free": 0}', '{"patch_limit": null, "disk_free": 0}', "[" * 100000):
            with self.subTest(spec=spec and spec[:40]):
                d = self.top / "agent-run-r1"
                (d / "sock").mkdir(parents=True)
                if spec is not None:
                    (d / "spec.json").write_text(spec)
                    (d / "base.tar").write_bytes(b"half")
                node, patch = self.fetched(d)
                self.assertEqual((node["reason"], node["patch_sha256"], patch), ("setup_error", None, b""))
                self.assertEqual(self.fetched(d)[0], node, "a second fetch gives the same")
                self.assertEqual(self.verb("remove", d).returncode, 0)
                self.assertEqual(json.loads(self.verb("look", d).stdout), {"left": []})

    def test_a_broken_spec_after_the_start_is_an_end_without_a_patch(self) -> None:
        d = self.folder(self.top)
        (d / "spec.json").write_text("{")
        node, _ = self.fetched(d)
        self.assertEqual((node["reason"], node["patch_sha256"]), ("unreachable", None))
        self.assertIn("spec.json", node["detail"])

    def test_a_broken_record_or_patch_is_made_again(self) -> None:
        """As after a power cut: the names are there, the bytes are not."""
        d = self.folder(self.top)
        (d / "box/work/good.txt").write_text("kept\n")
        self.end(d)
        for name, damage in (("node.json", b""), ("node.json", b"{}"), ("node.json", b"[" * 100000),
                             ("patch.diff", b"short"), ("patch.diff", None), ("agent.log", None)):
            with self.subTest(name=name, damage=damage and damage[:9]):
                if damage is None:
                    (d / "out" / name).unlink()
                else:
                    (d / "out" / name).write_bytes(damage)
                node, patch = self.fetched(d)
                self.assertIn(b"+kept", patch)
                self.assertEqual(node["patch_sha256"], hashlib.sha256(patch).hexdigest())

    def test_a_cut_of_the_log_that_fails_does_not_stop_the_end(self) -> None:
        d = self.folder(self.top)
        (d / "box/work/good.txt").write_text("kept\n")
        full = OSError(errno.ENOSPC, "No space left on device")
        with mock.patch.object(supervisor, "cut_log", side_effect=full):
            node = self.end(d)
        self.assertIsNotNone(node["patch_sha256"], node)
        self.assertIn("log", node["detail"])

    def test_a_log_with_holes_is_not_filled_when_the_disk_has_no_room_for_it(self) -> None:
        d = self.folder(self.top)
        spec = json.loads((d / "spec.json").read_text())
        (d / "spec.json").write_text(json.dumps({**spec, "disk_free": 1 << 60}))
        with open(d / "out/agent.log", "wb") as f:
            f.truncate(300 << 20)
        before = (d / "out/agent.log").stat()
        node = self.end(d)
        after = (d / "out/agent.log").stat()
        if before.st_blocks * 512 < before.st_size // 2:            # this file system has holes
            self.assertEqual((after.st_size, after.st_blocks), (before.st_size, before.st_blocks))
            self.assertIn("log", node["detail"])

    def test_without_room_for_the_record_the_space_of_the_run_is_freed(self) -> None:
        d = self.folder(self.top)
        (d / "box/work/good.txt").write_text("kept\n")

        def write_end(out: Path, node: dict[str, object]) -> None:
            if (d / "git").exists() or (d / "box").exists() or (d / "base.tar").exists():
                raise OSError(errno.ENOSPC, "No space left on device")
            REAL_WRITE_END(out, node)
        with mock.patch.object(supervisor, "write_end", write_end):
            node = self.end(d)
        self.assertIsNotNone(node["patch_sha256"], "the patch was saved before the space was freed")
        self.assertIn("+kept", (d / "out/patch.diff").read_text())

    def test_a_folder_that_cannot_be_renamed_is_still_removed(self) -> None:
        d = self.folder(self.top)
        with mock.patch.object(os, "rename", side_effect=OSError(errno.ENOSPC, "No space left on device")):
            self.assertTrue(tree.delete(d))
        self.assertFalse(d.exists())

    def test_every_link_name_that_git_refuses_is_named_and_the_rest_is_kept(self) -> None:
        d = self.folder(self.top)
        for i, name in enumerate(BAD_LINKS + GOOD_LINKS):
            (d / f"box/work/d{i:03}").mkdir()
            os.symlink("a.txt", d / f"box/work/d{i:03}" / name)
        (d / "box/work/.gitmodules:x").mkdir()              # the folder's name, refused for a link below it
        os.symlink("a.txt", d / "box/work/.gitmodules:x/link")
        (d / "box/work/good.txt").write_text("kept\n")
        node = self.end(d)
        self.assertIsNotNone(node["patch_sha256"], node)
        patch = (d / "out/patch.diff").read_text()
        self.assertIn("+kept", patch)
        self.assertEqual(node["missing_count"], len(BAD_LINKS) + 1)
        for i, name in enumerate(BAD_LINKS + GOOD_LINKS):
            self.assertEqual(f"d{i:03}/" in patch, name in GOOD_LINKS, name)
        self.assertNotIn(".gitmodules:x", patch)

    def test_each_refused_link_name_alone_is_named(self) -> None:
        d = self.folder(self.top)
        (d / "box/work/good.txt").write_text("kept\n")
        for name in BAD_LINKS:
            with self.subTest(name=name):
                os.symlink("a.txt", d / "box/work" / name)
                node = self.end(d)
                (d / "box/work" / name).unlink()
                self.assertIsNotNone(node["patch_sha256"], node)
                self.assertIn("+kept", (d / "out/patch.diff").read_text())
                self.assertEqual(node["missing"], [f"{name}: git refuses this name"])

    def test_the_patch_with_links_applies_and_gives_the_same_tree(self) -> None:
        d = self.folder(self.top)
        for i, name in enumerate(GOOD_LINKS + ["gitmod~1"]):
            (d / f"box/work/d{i:03}").mkdir()
            os.symlink(f"to-{i}", d / f"box/work/d{i:03}" / name)
        (d / "box/work/a.txt").rename(d / "box/work/moved.txt")
        (d / "box/work/run.sh").write_bytes(b"#!/bin/sh\r\n\0")
        (d / "box/work/run.sh").chmod(0o755)
        self.end(d)
        away = self.top / "apply"
        away.mkdir()
        (away / "a.txt").write_text("old\n")
        subprocess.run(["git", "init", "-q"], cwd=away, check=True)
        subprocess.run(["git", "apply", str(d / "out/patch.diff")], cwd=away, check=True, capture_output=True)
        for i, name in enumerate(GOOD_LINKS):
            self.assertEqual(os.readlink(away / f"d{i:03}" / name), f"to-{i}")
        self.assertEqual((away / "moved.txt").read_text(), "old\n")
        self.assertFalse((away / "a.txt").exists())
        self.assertEqual((away / "run.sh").read_bytes(), b"#!/bin/sh\r\n\0")
        self.assertTrue(os.access(away / "run.sh", os.X_OK))

    def test_ten_thousand_links_are_saved_or_named_in_bounded_time(self) -> None:
        """Every second one is refused; the number of git processes does not grow with the links."""
        d = self.folder(self.top)
        for i in range(10_000):
            (d / f"box/work/d{i:05}").mkdir()
            os.symlink("a.txt", d / f"box/work/d{i:05}" / ("gitmod~1" if i % 2 else "fine"))
        (d / "box/work/good.txt").write_text("kept\n")
        begin = time.monotonic()
        with mock.patch.object(tree.subprocess, "Popen", wraps=subprocess.Popen) as started:
            node = self.end(d)
        self.assertLess(time.monotonic() - begin, 60)
        self.assertLess(started.call_count, 20)
        self.assertEqual(node["missing_count"], 5000, node["detail"])
        patch = (d / "out/patch.diff").read_text()
        self.assertIn("+kept", patch)
        self.assertEqual(patch.count("new file mode 120000"), 5000)

    def test_git_is_stopped_when_the_disk_falls_below_the_limit_while_it_works(self) -> None:
        """The check fails only after the last byte went to git, as when another program fills the disk then."""
        d = self.folder(self.top)
        (d / "box/work/data").write_bytes(os.urandom(3 << 20))
        fake = self.top / "bin"
        fake.mkdir()
        flag = self.top / "all-sent"
        (fake / "git").write_text(f'#!/bin/sh\ncase "$*" in *fast-import*) cat >/dev/null; : >"{flag}"; exec sleep 30;; '
                                  f'*) exec "{supervisor.shutil.which("git")}" "$@";; esac\n')
        (fake / "git").chmod(0o700)
        real = tree.Budget.check

        def check(budget: tree.Budget, where: Path, planned: int = 0) -> None:
            real(budget._replace(disk_free=1 << 60) if flag.exists() else budget, where, planned)
        with mock.patch.dict(os.environ, {"PATH": f"{fake}:{os.environ['PATH']}"}), \
                mock.patch.object(tree, "GIT_WAIT_S", 8), mock.patch.object(tree.Budget, "check", check):
            node = self.end(d)
        self.assertIn("saving may take 0 bytes", node["detail"])
        self.assertFalse((d / "save").exists())


if __name__ == "__main__":
    unittest.main()
