"""End-to-end verbs against a fake node (#14140).

Why: proves start -> watch -> send -> stop -> follow-up -> finalize (twice)
-> teardown through the real CLI, agent, control socket and JSON-RPC pipe,
with `tests/fake_tcode.py` in place of `tcode serve --stdio` and the local
node in place of the remote node. No docker, no ssh.
Test: this file.
"""
# #14140: flow tests.

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
TC_RUN = HERE.parent / "tc-run"
sys.path.insert(0, str(HERE.parent))

from tc_run import measurements, metrics  # noqa: E402
from tc_run.rundir import pid_alive  # noqa: E402
from tests.test_metrics import doc_example, keys  # noqa: E402
from tests.test_mock_guard import stale_rev  # noqa: E402



def git(*args, cwd):
    subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True)


class FlowTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="tcr", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.repo = self.tmp / "repo"
        self.repo.mkdir()
        git("init", "-q", cwd=self.repo)
        (self.repo / "README").write_text("base\n")
        (self.repo / "blob.bin").write_bytes(bytes(range(256)))
        (self.repo / "run.sh").write_text("#!/bin/sh\n")
        (self.repo / "run.sh").chmod(0o755)
        git("add", "-A", cwd=self.repo)
        git("-c", "user.name=t", "-c", "user.email=t@invalid", "-c", "commit.gpgsign=false",
            "commit", "-qm", "base", cwd=self.repo)
        self.rpc_log = self.tmp / "rpc.log"
        self.fake = {"FAKE_TCODE_LOG": str(self.rpc_log), "FAKE_TCODE_SLICES": "8", "FAKE_TCODE_SLICE_S": "0.4"}
        self.env = {**os.environ, "TC_RUNS_DIR": str(self.tmp / "runs"), "TC_RUN_LOCAL_SERVE": self.serve()}
        self.run_id = None

    def serve(self, **fake):
        """`TC_RUN_LOCAL_SERVE` for the fake; #14140: its knobs ride in the argv, as a mock serve env is cut."""
        knobs = [f"{k}={v}" for k, v in {**self.fake, **fake}.items()]
        return json.dumps(["/usr/bin/env", *knobs, sys.executable, str(HERE / "fake_tcode.py")])

    def tearDown(self):
        runs = self.tmp / "runs"
        for run in sorted(runs.iterdir()) if runs.exists() else ():     # every one: a failed subtest leaves its agent
            state = json.loads((run / "run.json").read_text()) if (run / "run.json").exists() else {}
            if run.name == self.run_id or pid_alive(state.get("agent_pid")):
                self.tc("teardown", run.name, check=False)

    def tc(self, *args, check=True, env=None):
        proc = subprocess.run([str(TC_RUN), *args], capture_output=True, text=True,
                              env=env or self.env, timeout=120)
        if check:
            self.assertEqual(proc.returncode, 0, f"tc-run {args}: {proc.stdout}{proc.stderr}")
        return proc

    def run_dir(self):
        return self.tmp / "runs" / self.run_id

    def start(self, env=None, *extra):
        proc = self.tc("start", "--node", "local", "--repo", str(self.repo), "--sha", "HEAD",
                       "--task", "add hello", "--test", "test -f hello.txt", *extra, env=env)
        self.run_id = proc.stdout.strip().splitlines()[-1]
        return self.run_id

    def wait_for(self, predicate, what, limit=20.0):
        end = time.monotonic() + limit
        while time.monotonic() < end:
            if predicate():
                return
            time.sleep(0.1)
        self.fail(f"timed out waiting for {what}")

    def events(self):
        path = self.run_dir() / "events.jsonl"
        return [json.loads(x) for x in path.read_text().splitlines()] if path.exists() else []

    def status(self):
        out = self.tc("status", self.run_id).stdout
        return dict(line.split("=", 1) for line in out.splitlines())

    def task_runs(self):
        return [r["params"] for r in map(json.loads, self.rpc_log.read_text().splitlines())
                if r["method"] == "task.run"]

    def test_pm_max_turns_reaches_every_task_run_and_the_record(self):
        for given, want in (((), 1000), (("--pm-max-turns", "37"), 37)):
            with self.subTest(given=given):
                self.rpc_log.write_text("")
                run_id = self.start(None, *given)
                self.wait_for(lambda: self.status()["run.work_status"] == "done", "the first task's end")
                self.assertNotIn("task.ended_as", self.status())
                self.tc("follow-up", run_id, "more")
                self.assertEqual([p["max_turns"] for p in self.task_runs()], [want, want])
                self.assertEqual(json.loads((self.run_dir() / "run.json").read_text())["pm_max_turns"], want)
                self.tc("teardown", run_id)

    def test_pm_max_turns_out_of_range_is_refused_before_any_call(self):
        for bad in ("0", "-1", "4294967296"):
            with self.subTest(bad=bad):
                proc = self.tc("start", "--node", "local", "--repo", str(self.repo), "--sha", "HEAD", "--task", "t",
                               "--test", "true", "--pm-max-turns", bad, check=False)
                self.assertEqual(proc.returncode, 1, proc.stderr)
                self.assertIn("--pm-max-turns must be", proc.stderr)
        self.assertFalse(self.rpc_log.exists() and self.task_runs())

    def test_status_names_the_turn_limit_as_the_cause(self):
        self.env["TC_RUN_LOCAL_SERVE"] = self.serve(FAKE_TCODE_FINAL="turn_cap_exceeded")
        self.start()
        self.wait_for(lambda: self.status()["run.work_status"] == "failed", "the task's end")
        self.assertEqual(self.status()["task.ended_as"], "turn_cap_exceeded")

    # -- the reply must confirm the micro coder --------------------------------
    def assert_ended_for_mode(self, got, statuses):
        """The run failed for the mode, the session was cancelled, and the tcode process is gone."""
        path = self.run_dir() / "run.json"
        self.wait_for(lambda: json.loads(path.read_text()).get("stop"), "the stop")
        self.wait_for(lambda: not pid_alive(json.loads(path.read_text())["agent_pid"]), "the agent's exit")
        state = json.loads(path.read_text())
        self.assertEqual([t["status"] for t in state["tasks"]], statuses)
        self.assertNotIn("ended_as", state["tasks"][-1])
        self.assertEqual((state["node_status"], state["stop"]["by"]), ("failed", "mode-check"))
        self.assertIn('asked for coder_mode "micro"', state["node_error"])
        self.assertIn(got, state["node_error"])
        self.assertTrue(self.served("session.cancel"))
        self.assertFalse(pid_alive(state["local_serve_pid"]))
        self.assertEqual(json.loads((self.run_dir() / "metrics.json").read_text())["run"]["work_status"], "failed")

    def test_a_first_reply_that_does_not_confirm_micro_fails_the_start_and_ends_the_run(self):
        for reply, got in (("<missing>", "no coder_mode"), (None, "coder_mode null"),
                           ("daily-driver", 'coder_mode "daily-driver"'), ("Micro", 'coder_mode "Micro"')):
            with self.subTest(reply=reply):
                self.rpc_log.write_text("")
                self.env["TC_RUN_LOCAL_SERVE"] = self.serve(FAKE_TCODE_CODER_MODES=json.dumps([reply]))
                proc = self.tc("start", "--node", "local", "--repo", str(self.repo), "--sha", "HEAD",
                               "--task", "add hello", "--test", "true", check=False)
                self.run_id = proc.stdout.strip().splitlines()[-1]
                self.assertEqual(proc.returncode, 1, proc.stdout)
                self.assertIn(got, proc.stderr)
                self.assert_ended_for_mode(got, ["failed"])
                # Never attached, so what the task called is not known: never an empty list, which reads as none.
                self.assertEqual(json.loads((self.run_dir() / "metrics.json").read_text())["calls"], "unknown")

    def test_a_follow_up_reply_that_loses_micro_fails_and_ends_the_run(self):
        # The second case: the follow-up is already over (`finished`) when its reply arrives.
        for reply, got, fake in (("<missing>", "no coder_mode", {}),
                                 (None, "coder_mode null", {"FAKE_TCODE_SLICES": "0", "FAKE_TCODE_REPLY_S": "1"})):
            with self.subTest(reply=reply):
                self.rpc_log.write_text("")
                self.env["TC_RUN_LOCAL_SERVE"] = self.serve(FAKE_TCODE_CODER_MODES=json.dumps(["micro", reply]), **fake)
                run_id = self.start()
                self.wait_for(lambda: self.status()["run.work_status"] == "done", "the first task's end")
                proc = self.tc("follow-up", run_id, "more", check=False)
                self.assertEqual(proc.returncode, 1, proc.stdout)
                self.assertIn(got, proc.stderr)
                self.assert_ended_for_mode(got, ["done", "failed"])

    def test_start_fails_when_the_run_ends_right_after_its_session_starts(self):
        """The session id is on disk in every case; the failure comes at once, 1 s later, or when the node dies."""
        attach = {"FAKE_TCODE_REFUSE": "session.attach"}
        dies = {**attach, "FAKE_TCODE_REFUSE_AFTER_S": "9", "FAKE_TCODE_DIE_AFTER_S": "0.5"}
        for case, fake, want in (("at once", attach, "session.attach refused"),
                                 ("later", {**attach, "FAKE_TCODE_REFUSE_AFTER_S": "1"}, "session.attach refused"),
                                 ("node dies", dies, "connection reset")):
            with self.subTest(case=case):
                self.env["TC_RUN_LOCAL_SERVE"] = self.serve(**fake)
                proc = self.tc("start", "--node", "local", "--repo", str(self.repo), "--sha", "HEAD",
                               "--task", "add hello", "--test", "true", check=False)
                self.run_id = proc.stdout.strip().splitlines()[-1]
                self.assertIsNotNone(json.loads((self.run_dir() / "run.json").read_text())["session_id"])
                self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
                self.assertIn("start failed: ", proc.stderr)
                self.assertIn(want, proc.stderr)
                self.tc("teardown", self.run_id)

    def test_full_rehearsal_flow(self):
        run_id = self.start()
        self.wait_for(lambda: any(e["kind"] == "agent_done" for e in self.events()), "the coder's end")

        watched = self.tc("watch", run_id).stdout.splitlines()
        seqs = [int(line.split()[0]) for line in watched]
        self.assertEqual(seqs, sorted(set(seqs)), "seq must rise with no repeat")
        self.assertTrue(any("agent_spawned" in l and "micro-1" in l for l in watched), watched)
        self.assertTrue(any("tool_finished" in l and '"bash"' in l for l in watched), watched)
        resumed = self.tc("watch", run_id, "--after-seq", str(seqs[2])).stdout.splitlines()
        self.assertEqual(int(resumed[0].split()[0]), seqs[3])

        self.assertEqual(self.tc("send", run_id, "use tabs").stdout.strip(), "queued:true")
        self.wait_for(lambda: any("steer reached request: use tabs" in json.dumps(e)
                                  for e in self.events()), "the steer at the next request")

        self.assertEqual(self.tc("cancel", run_id).stdout.strip(), "status:cancelled")
        self.wait_for(lambda: self.status()["run.work_status"] == "cancelled", "work_status cancelled")

        out = self.tc("follow-up", run_id, "also add bye").stdout
        session_id = json.loads((self.run_dir() / "run.json").read_text())["session_id"]
        self.assertIn(f"session_id:{session_id}", out)
        self.tc("watch", run_id, "--follow")
        self.assertEqual(self.status()["run.work_status"], "done")

        runs = [json.loads(l)["params"] for l in self.rpc_log.read_text().splitlines()
                if json.loads(l)["method"] == "task.run"]
        self.assertEqual(len(runs), 2)
        for params in runs:
            self.assertEqual(params["coder_mode"], "micro")
            self.assertEqual(params["pm_model"], "bedrock/us.amazon.ergo-1.0")
            self.assertEqual(params["model_override"], "bedrock/us.amazon.ergo-1.0")
        self.assertNotIn("session_id", runs[0])
        self.assertEqual(runs[1]["session_id"], session_id)

        self.tc("finalize", run_id)
        first = (self.run_dir() / "metrics.json").read_bytes()
        first_extra = (self.run_dir() / "measurements.json").read_bytes()
        again = self.tc("finalize", run_id).stdout
        self.assertIn("already finalized", again)
        self.assertEqual((self.run_dir() / "metrics.json").read_bytes(), first)
        self.assertEqual((self.run_dir() / "measurements.json").read_bytes(), first_extra)

        doc = json.loads(first)
        self.assertEqual(metrics.validate(doc), [])
        self.assertEqual(keys(doc), keys(doc_example()), "metrics.json must be exactly schema 1")
        self.assertEqual(doc["test"], {"command": "test -f hello.txt", "exit_code": 0})
        self.assertIn("hello.txt", (self.run_dir() / "patch.diff").read_text())
        # #14140: the mock's request log came back, one line per call, with the steer in a later PM request.
        self.assertNotIn("mock-requests", (self.run_dir() / "patch.diff").read_text())
        recorded = [json.loads(l) for l in (self.run_dir() / "mock-requests.jsonl").read_text().splitlines()]
        self.assertEqual([r["call"] for r in recorded], list(range(len(recorded))))
        self.assertEqual(len(recorded), len(doc["calls"]))
        steered = [r for r in recorded if {"role": "user", "content": "use tabs"} in r["messages"]]
        self.assertTrue(steered and all(r["agent"] == "pm" for r in steered), recorded)
        self.assertGreater(steered[0]["call"], 1, "the steer is in a request after it was sent")
        extra = json.loads(first_extra)
        self.assertEqual(measurements.validate(extra), [])
        tree = extra["tree"]
        self.assertIs(tree["tested_matches_patched"], True, tree)
        self.assertEqual(tree["pinned"], tree["checkout"], "the checkout must rebuild the pinned tree")
        self.assertIsInstance(extra["phases_ms"]["test"], int)
        self.assertEqual(extra["container"]["peak_mem_bytes"], "unknown")  # the local node is not sampled
        self.assertEqual([t["status"] for t in doc["times"]["tasks"]], ["cancelled", "done"])
        self.assertEqual(doc["usage"]["pm"]["input_tokens"] > 0, True)
        self.assertIsInstance(doc["cost"]["known_usd"], (int, float))
        self.assertEqual(extra["model_latency"]["max_ms"], 20)
        self.assertEqual(len(extra["model_calls"]), len(doc["calls"]))

        out = self.tc("teardown", run_id).stdout.strip()
        self.assertEqual(out, "teardown:clean")
        final = json.loads((self.run_dir() / "metrics.json").read_text())
        self.assertEqual(final["teardown"], {"result": "clean", "leftover": []})
        self.assertEqual(final["run"]["node"]["status"], "decommissioned")
        self.assertIs(final["cost"]["is_final"], True)
        self.assertEqual(metrics.validate(final), [])
        self.assertFalse((self.run_dir() / "ctl.sock").exists())
        self.run_id = None

    def test_ctl_socket_is_owner_only(self):
        run_id = self.start()
        mode = (self.run_dir() / "ctl.sock").stat().st_mode & 0o777
        self.assertEqual(mode, 0o600)
        self.assertEqual(self.run_dir().stat().st_mode & 0o777, 0o700)
        self.assertEqual(self.tc("teardown", run_id).stdout.strip(), "teardown:clean")
        self.run_id = None

    def test_pipe_drop_marks_node_failed(self):
        env = {**self.env, "TC_RUN_LOCAL_SERVE": self.serve(FAKE_TCODE_DIE_AFTER_S="1.5", FAKE_TCODE_SLICE_S="2")}
        run_id = self.start(env=env)
        self.wait_for(lambda: self.status()["node.status"] == "failed", "node.status failed")
        status = self.status()
        self.assertIn("connection reset", status["node.error"])
        self.assertEqual(status["run.work_status"], "failed")
        self.assertEqual(self.tc("teardown", run_id).stdout.strip(), "teardown:clean")
        self.run_id = None


    def served(self, method):
        lines = [json.loads(l) for l in self.rpc_log.read_text().splitlines()] if self.rpc_log.exists() else []
        return [l["params"] for l in lines if l["method"] == method]

    def test_local_mock_run_gets_the_mock_mode_and_an_empty_credential_chain(self):
        """#14140: `--node local --mock-mode m` reaches tcode as TCODE_MOCK_LLM=m, and no credential does."""
        secrets = {"AWS_ACCESS_KEY_ID": "AKIAFAKEFORTESTS0001", "AWS_SECRET_ACCESS_KEY": "fake-secret",
                   "AWS_SESSION_TOKEN": "fake-token", "AWS_PROFILE": "operator-profile",
                   "OPENROUTER_API_KEY": "sk-or-fake", "ANTHROPIC_API_KEY": "sk-ant-fake",
                   "TCODE_MOCK_LLM": "inherited-mode"}
        self.start({**self.env, **secrets}, "--mock-mode", "echo-edit")
        self.wait_for(lambda: self.served("serve_env"), "the fake's ping")
        (seen,) = self.served("serve_env")
        self.assertEqual(seen["mock_llm"], "echo-edit")
        self.assertEqual(seen["cadence_turns"], "0")
        self.assertEqual(seen["aws"], {"AWS_EC2_METADATA_DISABLED": "true", "AWS_CONFIG_FILE": "/dev/null",
                                       "AWS_SHARED_CREDENTIALS_FILE": "/dev/null"})
        for name in secrets:
            if name != "TCODE_MOCK_LLM":
                self.assertNotIn(name, seen["names"])
        self.assertNotEqual(seen["home"], os.environ.get("HOME"))
        self.assertEqual(os.path.realpath(seen["cwd"]), os.path.realpath(seen["home"]))

    def test_a_stale_tcode_stops_the_start_before_any_session(self):
        """#14140: tcode 0.8.4 (before the record log and echo-edit) ends the run at start, nothing served."""
        stale = subprocess.run(["git", "log", "-1", "--format=%h %cd", "--date=short", stale_rev()],
                               cwd=HERE, capture_output=True, text=True, check=True).stdout.strip()
        env = {**self.env, "TC_RUN_LOCAL_SERVE": self.serve(FAKE_TCODE_VERSION=f"tcode 0.8.4 ({stale})")}
        proc = self.tc("start", "--node", "local", "--repo", str(self.repo), "--sha", "HEAD", "--task", "t",
                       "--test", "true", "--mock-mode", "echo-edit", env=env, check=False)
        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        self.assertIn("stale tcode 0.8.4", proc.stderr)
        self.run_id = proc.stdout.strip().splitlines()[-1]
        st = json.loads((self.run_dir() / "run.json").read_text())
        self.assertEqual(st["node_status"], "failed")
        self.assertIsNone(st["session_id"])
        self.assertIsNone(st["agent_pid"], "no agent started")
        self.assertEqual(self.served("serve_env") + self.served("task.run"), [], "no serve, no session")

    def test_a_binary_that_is_not_tcode_stops_the_start(self):
        env = {**self.env, "TC_RUN_LOCAL_SERVE": self.serve(FAKE_TCODE_VERSION="Python 3.12.1")}
        proc = self.tc("start", "--node", "local", "--repo", str(self.repo), "--sha", "HEAD", "--task", "t",
                       "--test", "true", env=env, check=False)
        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        self.assertIn("cannot tell the build", proc.stderr)
        self.run_id = proc.stdout.strip().splitlines()[-1]
        self.assertEqual(self.served("task.run"), [])

    def test_send_after_event_waits_for_the_coders_bash(self):
        """#14140: the steer goes after the coder's bash `tool_started`, so it lands in a later PM request."""
        env = {**self.env, "TC_RUN_LOCAL_SERVE": self.serve(FAKE_TCODE_BASH_S="1.5")}
        run_id = self.start(env)
        out = self.tc("send", run_id, "use tabs", "--after-event", "tool_started:bash", env=env).stdout
        self.assertEqual(out.strip(), "queued:true")
        events = self.events()
        bash = [e["seq"] for e in events if e["kind"] == "tool_started" and e["event"]["tool"] == "bash"]
        sent = [e["seq"] for e in events if e["kind"] == "session_input"]
        self.assertTrue(bash and sent and sent[0] > bash[0], events)
        self.wait_for(lambda: any("steer reached request: use tabs" in json.dumps(e) for e in self.events()),
                      "the steer at the next request")

    def test_send_after_event_refuses_when_the_task_ends_without_it(self):
        run_id = self.start()
        proc = self.tc("send", run_id, "use tabs", "--after-event", "tool_started:nope", "--wait-s", "60",
                       check=False)
        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        self.assertIn("no tool_started:nope event", proc.stderr)
        self.assertEqual([e for e in self.events() if e["kind"] == "session_input"], [], "nothing was sent")


class RunsRootTest(unittest.TestCase):
    """The parent of every run directory: `$TC_RUNS_DIR`, else a default under the user's home."""

    def test_runs_root_defaults_under_home_and_tc_runs_dir_wins(self):
        from unittest import mock

        from tc_run import rundir

        home = tempfile.mkdtemp(prefix="tchome", dir="/tmp")
        self.addCleanup(shutil.rmtree, home, True)
        env = {k: v for k, v in os.environ.items() if k != "TC_RUNS_DIR"}
        with mock.patch.dict(os.environ, {**env, "HOME": home}, clear=True):
            self.assertEqual(rundir.runs_root(), Path(home) / ".local/share/trusty-cloud/runs")
        with mock.patch.dict(os.environ, {**env, "HOME": home, "TC_RUNS_DIR": "/tmp/tc-elsewhere"}, clear=True):
            self.assertEqual(rundir.runs_root(), Path("/tmp/tc-elsewhere"))


if __name__ == "__main__":
    unittest.main()
