"""The copy of the coder's change outside the container, and the record of lost work (#14479).

Why: a stop removes the container by the deadline, also when the last save hangs; the change must not go with it.
What: the real agent over `tests/fake_evo.py`: a save that hangs at each of five exits, a copy that fails or is cut, a
node that does not answer, a second stop. The script that reads the change, with real git.
Test: this file.
"""
# #14479: recovery.

import errno
import json
import os
import shutil
import signal
import subprocess
import tempfile
import threading
import time
import types
import unittest
from pathlib import Path
from unittest import mock

from tc_run import agent, nodes, recovery, stops
from tc_run.rundir import RunDir, now_iso, pid_alive
from tests.test_completion import LIMIT_S, CompletionCase, setUpModule  # noqa: F401 - the known_hosts
from tests.test_stop_paths import RealAgentCase, wait_until

RUNNING = {"FAKE_TCODE_SLICES": 100000}
CHANGE = b"diff of the running task\n"


class CopyCase(CompletionCase):
    def setUp(self):
        super().setUp()
        fast = mock.patch.object(recovery, "COPY_EVERY_S", 0.3)
        fast.start()
        self.addCleanup(fast.stop)

    def copied(self):
        """The change that is outside the container now."""
        path = self.rd.path / "recovered.diff"
        return path.read_bytes() if path.exists() else None

    def up(self, **fake):
        """A run with a task, and time for a copy of its change."""
        self.launch(**fake)
        (self.evo / "patch").write_bytes(CHANGE)
        self.thread.start()
        self.assertTrue(wait_until(lambda: self.agent.state["tasks"], LIMIT_S))
        wait_until(lambda: self.copied() == CHANGE, 5)

    def assert_failed(self, recovered=CHANGE):
        """The run record, both metrics fields, `status` and a later verb say that the work is not saved."""
        state = self.rd.load()
        doc = json.loads(self.rd.metrics.read_text())
        with self.subTest(says="failed"):
            self.assertIs(state["stop"]["patch_saved"], False)
            self.assertEqual((state.get("work") or {}).get("result"), "failed")
            self.assertEqual((state["node_status"], state["teardown"]["result"]), ("failed", "failed"))
            self.assertEqual((doc["run"]["work_status"], doc["teardown"]["result"]), ("failed", "failed"))
        with self.subTest(says="exit status"):
            code, out, err = self.verb("stop", state["run_id"])
            self.assertEqual((code, "work=FAILED: " in out), (1, True), out + err)
        with self.subTest(says="what was recovered"):
            self.assertEqual(self.copied(), recovered)
            said = self.status().get("work", "")
            if recovered is None:
                self.assertIn("nothing was recovered", said)
                return state
            found = state["work"]["recovered"]
            self.assertEqual((found["path"], found["bytes"]), (str(self.rd.path / "recovered.diff"), len(recovered)))
            self.assertGreaterEqual(found["age_s"], 0)
            for text in (found["path"], found["at"], f"{found['age_s']} s before the stop"):
                self.assertIn(text, said)
        return state


class HungSaveTest(CopyCase):
    """The last save hangs: the copy survives, the container goes by the deadline, and the run is failed."""

    def check(self, by, fire, left=18, slow="", **fake):
        self.up(wait_s=600, **fake)
        (self.evo / "slow").write_text(f"600 git diff\n{slow}")
        self.leave(left)                                # of 120 s; the deadline's own stop comes at 12
        fire()
        self.thread.join(200)
        self.assertFalse(self.thread.is_alive(), "the stop hangs")
        state = self.rd.load()
        self.assertEqual(state["stop"]["by"], by)
        with self.subTest(says="the container is gone by the deadline"):
            self.assertEqual(state["cleanup"]["result"], "clean")
            self.assertLess(self.ended(state), 120)
        self.assertIsNotNone(self.agent.tunnel.poll(), "the model link")
        self.assert_nothing_left()
        self.assert_failed()

    def follow_up(self):
        self.assertTrue(wait_until(self.done, LIMIT_S), "tcode refuses a task while another runs")
        self.agent.task_reply_limit_s = 1.0
        threading.Thread(target=self.ask, args=("follow_up",), kwargs={"text": "more"}, daemon=True).start()

    def test_operator_stop(self):
        self.check("operator", lambda: threading.Thread(target=self.ask, args=("stop",), daemon=True).start(), **RUNNING)

    def test_signer_end(self):
        self.check("signer", lambda: self.sign_off({"event": "stop", "reason": "deadline"}), **RUNNING)

    def test_deadline(self):
        self.check("deadline", lambda: None, left=13, **RUNNING)

    def test_deadline_on_a_slow_node(self):
        """All containers go in one command: 2 s are kept for the removal, and each command takes 1.5 s."""
        self.check("deadline", lambda: None, left=13, slow="1.5 docker --context rootless rm -f", **RUNNING)

    def test_no_reply(self):
        self.check("no-reply", self.follow_up, FAKE_TCODE_NO_REPLY="[2]")

    def test_mode_check(self):
        self.check("mode-check", self.follow_up, FAKE_TCODE_CODER_MODES='["micro", "directed"]')


class LateFindingTest(CopyCase):
    """Another stop comes first while the reply to `task.run` is on its way, or while its mode is checked."""

    def test_a_wrong_mode_found_after_another_stop_began_stays_in_the_record(self):
        for when, by in (("before the reply is read", "deadline"), ("during the check", "deadline"),
                         ("during the check", "operator")):
            with self.subTest(when=when, by=by):
                self.up(wait_s=600, FAKE_TCODE_CODER_MODES='["micro", "directed"]')
                self.assertTrue(wait_until(self.done, LIMIT_S))
                real_call, real_check = self.agent.pipe.call, agent.mode_problem

                def other_first(by=by):
                    fire = self.agent.enforce_deadline if by == "deadline" else lambda: self.ask("stop")
                    threading.Thread(target=fire, daemon=True).start()
                    self.assertTrue(wait_until(lambda: self.agent.ending, LIMIT_S))

                def call(method, *args, **kwargs):
                    reply = real_call(method, *args, **kwargs)
                    if method == "task.run" and when == "before the reply is read":
                        other_first()
                    return reply

                def check(reply):
                    if when == "during the check":
                        other_first()
                    return real_check(reply)

                self.agent.pipe.call = call
                with mock.patch.object(agent, "mode_problem", check):
                    self.ask("follow_up", text="more")
                    self.join()
                state = self.rd.load()
                self.assertEqual((state["stop"]["by"], state["tasks"][-1]["status"]), (by, "failed"))
                self.assertEqual(json.loads(self.rd.metrics.read_text())["run"]["work_status"], "failed")
                self.assertIn('the reply had coder_mode "directed"', " ".join(state["stop"]["errors"]))
                self.assertIn('the reply had coder_mode "directed"', self.status()["stop.error"])
                self.assert_nothing_left()


class CopyTest(CopyCase):
    def stop(self):
        (self.evo / "fail").write_text("git diff")
        self.verb("stop", self.rd.path.name)
        self.join()

    def test_a_copy_that_fails_or_is_cut_never_replaces_a_good_one(self):
        def full(path, data, real=recovery.write_atomic):
            if path.name == "recovered.diff":
                raise OSError(errno.ENOSPC, "No space left on device")
            real(path, data)

        for how in ("the read fails", "the answer is cut", "the disk here is full"):
            with self.subTest(how=how):
                self.up(**RUNNING)
                self.assertEqual(self.copied(), CHANGE)
                if how == "the read fails":
                    (self.evo / "fail").write_text("git diff")
                elif how == "the answer is cut":
                    (self.evo / "cut").touch()
                patch = mock.patch.object(recovery, "write_atomic", full if "disk" in how else recovery.write_atomic)
                with patch:
                    (self.evo / "patch").write_bytes(b"a later change\n" * 9)
                    self.assertTrue(wait_until(lambda: self.agent.state.get("copy_error"), LIMIT_S), "no copy failed")
                    time.sleep(1)
                    self.assertFalse(self.agent.ending, "a copy that fails is no reason to stop")
                    self.stop()
                self.assertIn("last copy failed", self.status()["work"])
                self.assert_failed()

    def test_a_change_over_the_limit_is_a_failed_copy_and_a_failed_save_that_keeps_the_deadline(self):
        """The driver's own bound, against a node that sends without end: it stops reading, and holds and writes nothing."""
        with mock.patch.object(recovery, "PATCH_LIMIT", 1_000_000, create=True):
            self.up(wait_s=600, **RUNNING)
            (self.evo / "flood").touch()
            self.assertTrue(wait_until(lambda: self.agent.state.get("copy_error"), LIMIT_S), "a copy over the limit is good")
            self.assertIn("the change is too large: the limit is 1000000 bytes", self.agent.state["copy_error"])
            self.assertEqual(self.copied(), CHANGE)
            self.leave(13)
            self.join()
            state = self.assert_failed()
        self.assertEqual((state["stop"]["by"], state["cleanup"]["result"]), ("deadline", "clean"))
        self.assertIn("the change is too large", state["work"]["why"])
        self.assertLess(self.ended(state), 120)
        self.assertLess(int((self.evo / "flooded").read_text()), 3_000_000, "the driver read on")
        self.assertEqual([p.name for p in self.rd.path.glob("*patch*")], [])
        self.assert_nothing_left()

    def test_a_finalize_that_cannot_read_the_patch_exits_1_and_a_later_one_works(self):
        self.up(wait_s=600)
        self.assertTrue(wait_until(self.done, LIMIT_S))
        (self.evo / "fail").write_text("git diff")
        for _ in range(2):
            code, out, err = self.verb("finalize", self.rd.path.name)
            self.assertEqual((code, "no patch was read: " in err), (1, True), out + err)
            state = self.rd.load()
            self.assertEqual((state["finalized_at"], state["patch"]["bytes"], state.get("stop")), (None, None, None))
        (self.evo / "fail").unlink()
        code, out, err = self.verb("finalize", self.rd.path.name)
        self.assertEqual((code, out.strip()), (0, f"patch {len(CHANGE)} bytes; test exit 0"), err)
        self.assertEqual((self.rd.patch.read_bytes(), bool(self.rd.load()["finalized_at"])), (CHANGE, True))
        self.assertIn("already finalized", self.verb("finalize", self.rd.path.name)[1])

    def test_a_cut_answer_at_the_stop_is_no_saved_patch(self):
        self.up(**RUNNING)
        (self.evo / "cut").touch()
        code, out, err = self.verb("stop", self.rd.path.name)
        self.join()
        self.assertEqual((code, "patch_saved:false" in out), (1, True), out + err)
        self.assertFalse(self.rd.patch.exists())
        self.assertIn("incomplete", self.assert_failed()["work"]["why"])
        self.assert_nothing_left()

    def test_no_changes_is_saved_and_told_apart_from_a_failed_read(self):
        self.up(**RUNNING)
        (self.evo / "patch").write_bytes(b"")
        code, out, err = self.verb("stop", self.rd.path.name)
        self.join()
        self.assertEqual((code, "patch_saved:true (no changes)" in out), (0, True), out + err)
        self.assertEqual((self.rd.patch.read_bytes(), self.rd.load().get("work")), (b"", None))

    def test_work_with_no_copy_yet_is_failed_with_nothing_recovered(self):
        with mock.patch.object(recovery, "COPY_EVERY_S", 600.0):
            self.launch(**RUNNING)
            self.thread.start()
            self.assertTrue(wait_until(lambda: self.agent.state.get("boot_done"), LIMIT_S))
            self.stop()
        self.assert_failed(recovered=None)

    def test_a_copy_changed_after_its_record_is_not_called_verified(self):
        self.up(**RUNNING)
        with mock.patch.object(recovery, "COPY_EVERY_S", 600.0):
            time.sleep(2)                               # the copies end
            (self.rd.path / "recovered.diff").write_bytes(CHANGE[:5])
            self.stop()
        state = self.rd.load()
        self.assertIsNone(state["work"]["recovered"])
        self.assertIn("does not match", self.status()["work"])

    def test_a_node_that_does_not_answer_ends_bounded_unproven_and_failed(self):
        self.up(**RUNNING)
        (self.evo / "slow").write_text("600 ")
        begun = time.monotonic()
        with mock.patch.object(nodes, "NODE_CMD_TIMEOUT_S", 1.0):
            answer = self.ask("stop")["result"]
            self.join()
        self.assertLess(time.monotonic() - begun, 45)
        self.assertEqual((answer["cleanup"], answer["patch_saved"]), ("unproven", False))
        (self.evo / "slow").unlink()
        self.assert_failed()
        code, out, err = self.verb("cleanup", self.rd.path.name)       # it proves the removal, not the work
        self.assertEqual((code, "cleanup:clean" in out, "work=FAILED: " in out), (1, True, True), out + err)
        self.assertEqual(self.assert_failed()["cleanup"]["result"], "clean")
        self.assert_nothing_left()

    def test_a_second_stop_during_and_after_a_failed_one_changes_nothing(self):
        self.up(**RUNNING)
        (self.evo / "slow").write_text("600 git diff")
        answers = []
        askers = [threading.Thread(target=lambda: answers.append(self.ask("stop"))) for _ in range(2)]
        with mock.patch.object(nodes, "NODE_CMD_TIMEOUT_S", 3.0):
            for asker in askers:
                asker.start()
            for asker in askers:
                asker.join(LIMIT_S)
        self.join()
        self.assertEqual(answers[0]["result"], answers[1]["result"])
        before = self.assert_failed()
        for verb in ("stop", "teardown", "cleanup"):
            code, out, err = self.verb(verb, self.rd.path.name)
            self.assertEqual((code, "work=FAILED: " in out), (1, True), out + err)
        after = self.assert_failed()
        self.assertEqual((after["stop"], after["work"]), (before["stop"], before["work"]))

    def test_copies_end_with_the_run_and_a_good_stop_is_no_failure(self):
        self.up(**RUNNING)
        code, out, err = self.verb("stop", self.rd.path.name)
        self.join()
        self.assertEqual((code, "patch_saved:true cleanup:clean" in out), (0, True), out + err)
        self.assertEqual((self.rd.patch.read_bytes(), self.rd.load().get("work")), (CHANGE, None))
        self.assert_nothing_left()


class KilledAgentTest(RealAgentCase):
    def test_after_a_kill_every_verb_calls_the_work_failed(self):
        for verb in (("stop",), ("teardown",), ("cleanup",), ("cleanup", "--all")):
            with self.subTest(verb=verb):
                shutil.rmtree(self.runs, True)
                self.new_node()
                self.start()
                os.kill(self.state["agent_pid"], signal.SIGKILL)
                self.gone(self.state["agent_pid"])
                self.assertFalse(pid_alive(self.state["agent_pid"]))
                run_id = self.state["run_id"]
                code, out, err = self.verb(*verb, *([] if "--all" in verb else [run_id]))
                self.assertEqual((code, "work=FAILED: " in out), (1, True), out + err)
                state = self.rd.load()
                self.assertEqual((state["work"]["result"], state["teardown"]["result"]), ("failed", "failed"))
                self.assert_nothing_left()


class ReadTest(unittest.TestCase):
    """The script itself, with real git, on the local node."""

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="tcv", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.state = {"run_id": "r1", "node": "local", "times": {"started": now_iso()}, "deadline_s": 60}
        self.node = nodes.make_node(self.state, RunDir(self.tmp))
        self.work = Path(self.node.workdir)
        self.work.mkdir()
        self.git("init", "-q")
        (self.work / "a.txt").write_text("a\n")
        self.commit("base")
        self.state["checkout_tree"] = self.git("rev-parse", "HEAD^{tree}")

    def git(self, *args):
        return subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@invalid", "-c", "commit.gpgsign=false",
                               *args], cwd=self.work, capture_output=True, check=True, text=True).stdout.strip()

    def commit(self, what):
        self.git("add", "-A")
        self.git("commit", "-qm", what)

    def read(self):
        return recovery.read(self.node, self.state, 30)

    def files(self):
        return {str(p.relative_to(self.work)): (p.read_bytes(), p.stat().st_mtime_ns)
                for p in self.work.rglob("*") if p.is_file()}

    def test_it_changes_neither_the_work_tree_nor_the_index_nor_the_objects(self):
        (self.work / "a.txt").write_text("changed\n")
        (self.work / "new.txt").write_text("new\n")
        (self.work / ".git" / "index.lock").touch()     # the coder's own git runs
        before = self.files()
        patch, _ = self.read()
        self.assertEqual(self.files(), before)
        self.assertIn(b"+changed", patch)
        self.assertIn(b"new.txt", patch)

    def test_no_changes_is_an_empty_patch_and_a_failed_read_is_an_error(self):
        self.assertEqual(self.read(), (b"", self.state["checkout_tree"]))
        shutil.rmtree(self.work / ".git")
        with self.assertRaises(nodes.NodeError):
            self.read()

    def test_a_change_over_the_limit_is_not_sent(self):
        (self.work / "big.txt").write_text("a line of the change\n" * 500)
        size = len(self.read()[0])
        with mock.patch.object(recovery, "PATCH_LIMIT", size, create=True):
            self.assertEqual(len(self.read()[0]), size)
        with mock.patch.object(recovery, "PATCH_LIMIT", size - 1, create=True), \
                self.assertRaisesRegex(nodes.NodeError, f"the change is too large: {size} bytes, the limit is {size - 1}"):
            self.read()

    def test_a_change_the_coder_committed_is_in_the_patch(self):
        (self.work / "a.txt").write_text("committed\n")
        self.commit("by the coder")
        self.assertIn(b"+committed", self.read()[0])

    def test_an_answer_that_is_not_whole_is_refused(self):
        (self.work / "a.txt").write_text("changed\n")
        whole = self.node.shell(recovery.script(self.state))
        for answer in (b"", whole[:20], whole[:-1], whole[20:], b"x" + whole):
            with self.subTest(size=len(answer)), self.assertRaisesRegex(nodes.NodeError, "incomplete"):
                recovery.verified(answer)

    def test_a_stop_leaves_time_for_the_removal_whatever_its_cause(self):
        for deadline, left, want in ((1800, 1000, 60), (1800, 60, 50), (300, 30, 25), (1800, 5, 1)):
            with self.subTest(deadline=deadline, left=left), mock.patch.object(stops, "remaining_s", lambda _: left):
                agent = types.SimpleNamespace(state={"deadline_s": deadline}, completion=types.SimpleNamespace(claimed=False))
                self.assertEqual(stops.save_limit_s(agent, False), want)


if __name__ == "__main__":
    unittest.main()
