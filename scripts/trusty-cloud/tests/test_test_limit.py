"""The test container's own time limit (#14479).

Why: only the driver ended the test container, so a lost node, a driver's own time-out or a killed driver left it running.
What: over `tests/fake_evo.py`, which runs the real limit with the host's `timeout`: the ways a driver leaves a test, the
real agent on a node that is lost, `finalize` near and after the deadline; the whole test script under the limit.
Test: this file.
"""
# #14479: the test container's limit.

import datetime
import json
import os
import shlex
import shutil
import signal
import subprocess
import time
from pathlib import Path
from unittest import mock

from tc_run import nodes, ops
from tc_run.rundir import now_utc, parse_iso, pid_alive
from tests.test_completion import LIMIT_S, CompletionCase, setUpModule  # noqa: F401 - the known_hosts
from tests.test_stop_paths import git, wait_until

GRACE_S = 1             # for the real 10, to keep the tests short
START_S = 4             # a slow start of the container's processes, on a loaded host


class TestLimitTest(CompletionCase):
    def setUp(self):
        super().setUp()
        grace = mock.patch.object(nodes, "KILL_GRACE_S", GRACE_S)
        grace.start()
        self.addCleanup(grace.stop)
        self.inside = self.tmp / "inside"       # the pids of the test's processes
        self.addCleanup(self.end_inside)

    def end_inside(self):
        for pid in self.its_pids():
            if pid_alive(pid):
                os.kill(pid, signal.SIGKILL)

    def its_pids(self):
        return [int(x) for x in self.inside.read_text().split()] if self.inside.exists() else []

    def commands(self):
        """Name, a test command that runs for 60 s, and how many processes it writes down."""
        note = f">> {self.inside}"
        loop = "i=0; while [ $i -lt 300 ]; do sleep 0.2; i=$((i+1)); done"
        return (("ignores SIGTERM", f"trap '' TERM; echo $$ {note}; {loop}", 1),
                ("starts children", f"sleep 60 & echo $! {note}; (sh -c 'echo $$ {note}; {loop}'; :) & echo $$ {note}; sleep 60", 3),
                ("children ignore SIGTERM", f"(trap '' TERM; sh -c 'echo $$ {note}; {loop}'; :) & echo $$ {note}; wait", 2))

    def left(self, state, seconds):
        """`seconds` are left of a deadline of 120 s."""
        state["times"]["started"] = (now_utc() - datetime.timedelta(seconds=120 - seconds)).isoformat()
        state["deadline_s"] = 120
        return parse_iso(state["times"]["started"]).timestamp() + 120

    def assert_ends_itself(self, end):
        """Every process of the test lives before `end`, and none a grace and a start later."""
        self.assertLess(time.time(), end, "too slow to tell")
        self.assertTrue(all(pid_alive(p) for p in self.its_pids()), "the test ended too early")
        gone = wait_until(lambda: not any(pid_alive(p) for p in self.its_pids()), max(0, end + GRACE_S + START_S - time.time()))
        self.assertTrue(gone, "the test outlives the deadline")

    def test_a_test_that_its_driver_left_ends_by_the_deadline(self):
        """The driver's ssh is lost, the driver's own wait for the test is over, or the driver is killed and its ssh lives."""
        for leaves in ("lost", "timed out", "killed"):
            for name, command, count in self.commands():
                with self.subTest(leaves=leaves, test=name):
                    self.launch(test=command)
                    self.inside.unlink(missing_ok=True)
                    end = self.left(self.agent.state, 6)
                    node = nodes.make_node(self.agent.state, self.rd)
                    if leaves == "timed out":
                        with self.assertRaises(subprocess.TimeoutExpired):
                            node.run_test(b"", command, 2)
                    else:
                        ssh = subprocess.Popen(node.test_argv()[0], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                               start_new_session=True)
                        self.addCleanup(ssh.stdout.close)
                        self.addCleanup(ssh.wait)
                        self.addCleanup(ssh.kill)
                    self.assertTrue(wait_until(lambda count=count: len(self.its_pids()) == count, 4))
                    if leaves == "lost":
                        ssh.kill()
                    self.assert_ends_itself(end)

    def test_a_node_lost_in_the_automatic_test_step(self):
        _, command, count = self.commands()[0]
        self.launch(test=f"echo TC_TEST_EXIT=0; {command}")
        end = self.left(self.agent.state, 25)           # the driver's own stop comes 12 s before the deadline
        self.thread.start()
        self.assertTrue(wait_until(lambda: len(self.its_pids()) == count, LIMIT_S))
        (self.evo / "fail").write_text("docker")
        self.join()
        state = self.rd.load()
        self.assertEqual((state["stop"]["by"], state["cleanup"]["result"]), ("deadline", "unproven"))
        self.assertIsNone((state["test_run"] or {}).get("exit_code"))
        self.assert_ends_itself(end)

    def ended_run(self, test):
        """An ended run with a saved patch, whose test gave no result: the node did not answer. Its run.json."""
        self.launch()
        (self.evo / "fail").write_text("TC_TEST=")
        self.thread.start()
        self.join()
        (self.evo / "fail").unlink()
        state = self.rd.load()
        state["test"] = test
        return state

    def finalize(self, why, seconds):
        """`finalize` with `seconds` left: exit 1, and `why` in both texts. The record of the test afterwards."""
        state = self.rd.load()
        self.left(state, seconds)
        self.rd.save(state)
        code, out, err = self.verb("finalize", state["run_id"])
        self.assertEqual(code, 1, out + err)
        self.assertIn(f"; test exit unknown: {why}", out)
        self.assertIn(why, err)
        self.assertEqual(json.loads(self.rd.metrics.read_text())["test"]["exit_code"], "unknown")
        return self.rd.load()["test_run"]

    TOO_LATE = "the test was not started: the run's deadline has passed"

    def test_a_test_that_the_limit_ends_is_no_pass(self):
        state = self.ended_run("echo TC_TEST_EXIT=0; sleep 20")      # what it prints is not the driver's own line
        self.rd.save(state)
        why = "the test was ended at the run's deadline, by its container's own limit"
        saved, log = self.finalize(why, 5), self.rd.test_log.read_text()
        self.assertIsNone(saved["exit_code"])
        self.assertIn(why, saved["error"])
        self.assertIn(why, log)
        self.assertIn("TC_TEST_EXIT=0", log, "the output is kept")
        self.assert_nothing_left()

    def test_after_the_deadline_no_test_starts_and_the_last_one_stays_on_record(self):
        for log in (b"the output of the last test\n", None):
            with self.subTest(log=log):
                state = self.ended_run("true")
                if log is None:                 # no test step came to its end: `test_run` is None, and there is no file
                    state["test_run"] = None
                    self.rd.test_log.unlink()
                else:
                    self.rd.test_log.write_bytes(log)
                self.rd.save(state)
                before = (self.evo / "steps").read_text().count("TC_TEST=")
                for seconds in (1, 0, -4000):
                    self.assertEqual(self.finalize(self.TOO_LATE, seconds), state["test_run"])
                    self.assertEqual(self.rd.test_log.read_bytes() if self.rd.test_log.exists() else None, log)
                self.assertEqual((self.evo / "steps").read_text().count("TC_TEST="), before, "no container was started")
                self.assert_nothing_left()

    def test_a_result_from_before_a_later_task_is_not_the_one_of_the_new_patch(self):
        """As a follow-up leaves the record: `finalized_at` is None, and `test_run` is the earlier patch's."""
        state = self.ended_run("true")
        state["test_run"] = {**state["test_run"], "exit_code": 0, "error": None}
        state["finalized_at"] = None
        self.rd.save(state)
        self.assertIsNone(self.finalize(self.TOO_LATE, 0))

    def test_the_manual_test_of_the_readme_works_from_the_run_directory(self):
        """Its shell blocks as they are; `ssh` and `docker` only pass the command on to this host."""
        (self.repo / "a.txt").write_text("a\n")
        (self.repo / "ignored.log").write_text("tracked although ignored\n")
        (self.repo / ".gitignore").write_text("*.log\n")
        git("add", "-A", "-f", cwd=self.repo)
        me = ("-c", "user.name=t", "-c", "user.email=t@invalid", "-c", "commit.gpgsign=false")
        git(*me, "commit", "-qm", "a", cwd=self.repo)
        text = (Path(nodes.__file__).parents[1] / "README.md").read_text()
        part = text.split("## Test a saved patch by hand\n")[1].split("\n## ")[0].split("```\n")
        evo = next(line for line in text.splitlines() if line.startswith("evo() {"))
        tools = self.tmp / "tools"
        tools.mkdir()
        (tools / "ssh").write_text('#!/bin/sh\nfor last; do :; done\nexec sh -c "$last"\n')
        (tools / "docker").write_text('#!/bin/sh\nwhile [ "$1" != test:1 ]; do shift; done\nshift\nexec "$@"\n')
        for tool in tools.iterdir():
            tool.chmod(0o755)
        for patched in (True, False):
            for want in (0, 3):
                with self.subTest(patched=patched, want=want):
                    self.launch(test=f"grep -q \"it's new\" a.txt; [ $? = {0 if patched else 1} ] && test -f ignored.log && exit {want}")
                    state = self.agent.state
                    ops.prepare_source(state, self.rd)
                    if patched:
                        (self.repo / "a.txt").write_text("a\nit's new\n")
                    diff = subprocess.run(["git", "diff", "--binary", "HEAD"], cwd=self.repo, capture_output=True, check=True).stdout
                    self.rd.patch.write_bytes(diff)
                    git("add", "-A", cwd=self.repo)
                    tree = subprocess.run(["git", "write-tree"], cwd=self.repo, capture_output=True, text=True, check=True)
                    git("reset", "-q", "--hard", cwd=self.repo)
                    state["patch"] = {"tree": tree.stdout.strip(), "bytes": len(diff)}
                    self.rd.save(state)
                    script = "\n".join((evo, part[1].replace("<run directory>", str(self.rd.path)), part[3]))
                    done = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=60, cwd=self.tmp, env={
                        **os.environ, "PATH": f"{tools}:{os.environ['PATH']}", "TMPDIR": str(self.tmp),
                        "TC_KNOWN_HOSTS": "/dev/null", "TC_NODE_HOST": "node.example.invalid"})
                    self.assertIn("the patched tree is in ", done.stdout, done.stderr)
                    self.assertIn(f"test exit {want}\n", done.stdout, done.stderr)

    def test_the_whole_test_script_keeps_its_result_under_the_limit(self):
        """The words after the image, run on this host with real git: the exit code and the output are the test's own."""
        (self.repo / "a.txt").write_text("a\n")
        git("add", "a.txt", cwd=self.repo)
        git("-c", "user.name=t", "-c", "user.email=t@invalid", "-c", "commit.gpgsign=false", "commit", "-qm", "a", cwd=self.repo)
        self.launch(test="echo the output; echo an error >&2; exit 7")
        state, node = self.agent.state, nodes.make_node(self.agent.state, self.rd)

        def on_this_host(argv, stdin, timeout, env=None, check=True):
            words = shlex.split(argv[-1])
            return subprocess.run(words[words.index("test:1") + 1:], input=stdin, capture_output=True, timeout=60,
                                  env={**os.environ, **env})

        node.run = on_this_host
        ops.run_test_step(state, self.rd, node, b"")
        log = self.rd.test_log.read_text()
        self.assertEqual((state["test_run"]["exit_code"], state["test_run"].get("error")), (7, None), log)
        self.assertIn("the output\nan error\nTC_TEST_EXIT=7\n", log)
        self.assertEqual(state["test_run"]["base_tree"], state["base_tree"])
        with self.subTest(image="without timeout"):
            tools = self.tmp / "tools"
            tools.mkdir()
            for tool in ("sh", "date"):
                (tools / tool).symlink_to(Path(shutil.which(tool)))
            with mock.patch.dict(os.environ, {"PATH": str(tools)}):
                proc = node.run_test(b"", "true", 5)
            self.assertEqual(proc.returncode, 127, "no limit, no test")
            self.assertNotIn(b"TC_TEST_EXIT", proc.stdout)
