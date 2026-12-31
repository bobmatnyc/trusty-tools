"""The live-proof fixes, offline: fake upstream, container deadline, unproven cleanup, credential isolation (#14140).

Why: a live run needs (a) a fake
Bedrock rehearsal that can never count as acceptance, (b) a deadline that
holds inside the container when the Studio loses the node, (c) a stop record on
an unreachable node and a later `tc-run cleanup`, and the credential kept on
the Studio.
What: argv and state checks on `EvoNode`, `cli.new_state` refusals, the
real `container/start.sh` with a stand-in `timeout`, and a real agent whose
node commands go through `tests/fake_ssh.py` on PATH. No docker, ssh or
terraform runs.
Test: this file.
"""
# #14140: live-proof fix tests.

import base64
import hashlib
import io
import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(HERE))

from tc_run import cli, measurements, metrics, nodes, ops, stops  # noqa: E402
from tc_run.agent import Agent  # noqa: E402
from tc_run.rundir import RunDir, now_iso  # noqa: E402
from test_stops import FakePipe, StopCase  # noqa: E402
from pinned import pin_known_hosts  # noqa: E402

FAKE_SSH = HERE / "fake_ssh.py"
START_SH = ROOT / "container" / "start.sh"
RUN_ID = "r20261223-230000-abcd"
UNREACHABLE_BOUND_S = 10.0
README_MD = ROOT / "README.md"


def setUpModule():
    unittest.addModuleCleanup(pin_known_hosts())


def tmpdir(case, prefix):
    path = Path(tempfile.mkdtemp(prefix=prefix, dir="/tmp"))
    case.addCleanup(shutil.rmtree, path, True)
    return path


def signer_log(path, fake, port=8711):
    """A signer log whose start line names a fake or the real upstream."""
    upstream = "http://127.0.0.1:8790" if fake else "https://bedrock-runtime.us-east-1.amazonaws.com"
    path.write_text(json.dumps({"event": "start", "pid": os.getpid(), "port": port, "upstream": upstream,
                                "upstream_fake": fake}) + "\n")
    return str(path)


def start_args(*extra):
    return cli._parser().parse_args([
        "start", "--node", "evo", "--image", "trusty-cloud-node:0123456789ab", "--repo", "/tmp", "--sha", "HEAD",
        "--test-image", "test:1", "--task", "t", "--test", "true", "--signer-url", "http://127.0.0.1:8711",
        "--fwd-image", "python:3.12-slim@sha256:" + "0" * 64, *extra])


def evo_state(**over):
    state = cli.new_state(cli._parser().parse_args([
        "start", "--node", "evo", "--image", "trusty-cloud-node:0123456789ab", "--repo", "/tmp", "--sha", "HEAD",
        "--test-image", "test:1", "--task", "t", "--test", "true", "--deadline-min", "30"]), RUN_ID)
    state.update(over)
    return state


def ended_signer():
    """#14626: a link run always has a signer. This one is gone: its pid is another process now, this one."""
    return {"signer_log": "none", "signer_process": {"pid": os.getpid(), "started": "2026-01-01T00:00:00Z", "why": None}}


class FakeUpstreamDriverTests(unittest.TestCase):
    """(a) `--model fake-upstream`: the link opens as for live; it is refused with a real Ergo run, never accepted."""

    def test_fake_upstream_opens_the_link_like_live_with_only_the_signer_url_and_dummy_keys(self):
        node = nodes.make_node(evo_state(model="fake-upstream", signer_url="http://127.0.0.1:8711"),
                               RunDir(Path("/nonexistent")))
        self.assertTrue(node.has_link())
        docker = shlex.split(node.serve_argv()[-1])
        env = [docker[i + 1] for i, a in enumerate(docker) if a == "-e"]
        self.assertIn("AWS_ENDPOINT_URL_BEDROCK_RUNTIME=http://127.0.0.1:8711", env)
        self.assertIn("AWS_ACCESS_KEY_ID=tc-dummy", env)
        self.assertFalse([e for e in env if e.startswith("TCODE_MOCK")], env)

    def test_start_refuses_a_fake_upstream_signer_for_a_live_ergo_run(self):
        log = signer_log(tmpdir(self, "tcf") / "signer.jsonl", fake=True)
        with self.assertRaises(cli.UsageError) as ctx:
            cli.new_state(start_args("--model", "live", "--signer-log", log), RUN_ID)
        self.assertIn("fake upstream", str(ctx.exception))

    def test_start_refuses_a_real_bedrock_signer_for_a_fake_upstream_run(self):
        log = signer_log(tmpdir(self, "tcf") / "signer.jsonl", fake=False)
        with self.assertRaises(cli.UsageError) as ctx:
            cli.new_state(start_args("--model", "fake-upstream", "--signer-log", log), RUN_ID)
        self.assertIn("real Bedrock", str(ctx.exception))

    def test_start_refuses_a_link_run_whose_signer_has_not_started(self):
        tmp = tmpdir(self, "tcf")
        (tmp / "empty.jsonl").write_text("")
        for model in ("live", "fake-upstream"):
            for log in (tmp / "missing.jsonl", tmp / "empty.jsonl"):
                with self.subTest(model=model, log=log.name), self.assertRaises(cli.UsageError) as ctx:
                    cli.new_state(start_args("--model", model, "--signer-log", str(log)), RUN_ID)
                self.assertIn("start the signer first", str(ctx.exception))

    def test_start_takes_the_last_start_line_of_a_restarted_signer(self):
        path = tmpdir(self, "tcf") / "signer.jsonl"
        signer_log(path, fake=True)
        with open(path, "a", encoding="utf-8") as f:
            f.write(json.dumps({"event": "stop", "reason": "signal"}) + "\n")
            f.write(json.dumps({"event": "start", "pid": 1, "upstream_fake": False}) + "\n")
        state = cli.new_state(start_args("--model", "live", "--signer-log", str(path)), RUN_ID)
        self.assertEqual(state["upstream"], "bedrock")

    def test_fake_upstream_run_is_named_a_fake_and_never_accepted(self):
        log = signer_log(tmpdir(self, "tcf") / "signer.jsonl", fake=True)
        state = cli.new_state(start_args("--model", "fake-upstream", "--signer-log", log), RUN_ID)
        self.assertEqual(state["upstream"], "fake")
        self.assertEqual(state["model"], "fake-upstream")
        state["accepted"] = True          # even a reviewer's yes cannot make a rehearsal count
        doc = metrics.build(state, [], None)
        self.assertIs(doc["run"]["accepted"], False)
        self.assertEqual(metrics.validate(doc), [])
        self.assertEqual(measurements.build(state, [])["upstream"], "fake")
        live = cli.new_state(start_args("--model", "live", "--signer-log",
                                        signer_log(tmpdir(self, "tcf") / "s.jsonl", fake=False)), RUN_ID)
        live["accepted"] = True
        self.assertIs(metrics.build(live, [], None)["run"]["accepted"], True)

    def test_signer_watch_stops_the_run_when_a_restarted_signer_changes_upstream(self):
        for expect_fake, line_fake in ((False, True), (True, False)):
            with self.subTest(expect_fake=expect_fake):
                watch = stops.SignerWatch("/nonexistent", lambda r: None, None, expect_fake=expect_fake)
                reason = watch.line_reason(json.dumps({"event": "start", "pid": 1, "upstream_fake": line_fake}))
                self.assertIn("upstream", reason or "")
        watch = stops.SignerWatch("/nonexistent", lambda r: None, None, expect_fake=True)
        self.assertIsNone(watch.line_reason(json.dumps({"event": "start", "pid": 1, "upstream_fake": True})))


class ContainerDeadlineTests(unittest.TestCase):
    """(b) the hard limit runs inside the container, so it holds when the Studio loses the node."""

    def test_serve_passes_the_container_deadline_and_the_kill_grace(self):
        state = evo_state()
        docker = shlex.split(nodes.make_node(state, RunDir(Path("/nonexistent"))).serve_argv()[-1])
        env = dict(docker[i + 1].split("=", 1) for i, a in enumerate(docker) if a == "-e")
        deadline = int(env["TC_DEADLINE_S"])
        self.assertTrue(1795 <= deadline <= 1800, deadline)
        self.assertEqual(env["TC_KILL_GRACE_S"], str(nodes.KILL_GRACE_S))
        self.assertLess(docker.index("-e"), docker.index(state["image"]), "env flags come before the image")

    def test_container_deadline_never_passes_the_run_deadline(self):
        started = "2026-12-23T23:00:00.000Z"
        state = evo_state(times={"started": started, "checkout_done": None, "ended": None})
        from tc_run import rundir

        with mock.patch.object(rundir, "now_utc", return_value=rundir.parse_iso("2026-12-23T23:25:00.000Z")):
            self.assertEqual(nodes.container_deadline_s(state), 300)

    def test_forwarder_runs_under_the_same_hard_limit(self):
        state = evo_state(model="fake-upstream", signer_url="http://127.0.0.1:8711",
                          fwd_image="python:3.12-slim@sha256:" + "0" * 64, evo_dir=f"/home/user/tc-runs/{RUN_ID}")
        argv = shlex.split(nodes.make_node(state, RunDir(Path("/nonexistent"))).forwarder_argv()[-1])
        after = argv[argv.index(state["fwd_image"]) + 1:]
        self.assertEqual(after[:3], ["timeout", "-k", str(nodes.KILL_GRACE_S)])
        self.assertTrue(1795 <= int(after[3]) <= 1800, after)
        self.assertEqual(after[4:6], ["python3", "-I"])

    def test_driver_stops_before_the_container_limit_so_the_patch_is_saved(self):
        self.assertEqual(nodes.driver_lead_s({"deadline_s": 1800}), 60)
        self.assertEqual(nodes.driver_lead_s({"deadline_s": 180}), 18)
        self.assertGreater(nodes.KILL_GRACE_S, 0)

    def test_start_refuses_a_run_deadline_above_30_minutes_or_not_above_0(self):
        """#14140: the run deadline is capped like the signer's MAX_DEADLINE_MIN, for every run."""
        for minutes in ("30.5", "31", "600", "0", "-1"):
            for model in ("mock", "fake-upstream"):
                with self.subTest(minutes=minutes, model=model):
                    extra = ["--model", model, "--signer-url", "http://127.0.0.1:8711"] if model != "mock" else []
                    args = cli._parser().parse_args([
                        "start", "--node", "local", "--repo", "/tmp", "--sha", "HEAD", "--task", "t",
                        "--test", "true", "--deadline-min", minutes, *extra])
                    with self.assertRaisesRegex(cli.UsageError, "--deadline-min"):
                        cli.new_state(args, RUN_ID)
        self.assertEqual(evo_state()["deadline_s"], 1800, "30 minutes is accepted")

    def test_gate_bounds_both_deadline_step_runs_and_removes_them_by_name(self):
        """#14140: gate step (i) cannot hang the node window: each run is under `timeout 60` and named for cleanup."""
        text = (ROOT / "container" / "gate.sh").read_text()
        step = text[text.index("# --- (i)"):]
        runs = [line for line in step.splitlines() if '"${DOCKER[@]}" run ' in line]
        self.assertEqual(len(runs), 2, runs)
        if "STEP_BOUND_S" in step:
            self.assertRegex(text, r"(?m)^STEP_BOUND_S=60\b")
        cleanup_fn = text[text.index("cleanup() {"):text.index("trap cleanup EXIT")]
        for line in runs:
            with self.subTest(line=line):
                self.assertRegex(line.lstrip(), r'^timeout (-k \d+ )?(60|"\$STEP_BOUND_S") "\$\{DOCKER\[@\]\}" run ')
                name = re.search(r'--name "?(\$\w+)"?', line)
                self.assertIsNotNone(name, "the run has a --name")
                self.assertIn(f'"{name.group(1)}"', cleanup_fn, "cleanup() removes the run by that name")

    def start_sh(self, env, *args):
        tmp = tmpdir(self, "tcs")
        script = tmp / "start.sh"
        script.write_text(START_SH.read_text().replace("/opt/trusty-cloud/landlock-check", "/usr/bin/true"))
        return subprocess.run(["/bin/sh", str(script), *args], capture_output=True, text=True, timeout=30,
                              env={"PATH": f"{HERE / 'fake_start_bin'}:/usr/bin:/bin", **env})

    def test_start_sh_runs_tcode_under_timeout_with_the_driver_values(self):
        proc = self.start_sh({"TC_DEADLINE_S": "1795", "TC_KILL_GRACE_S": "10"})
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(proc.stdout.strip(), "timeout -k 10 1795 tcode serve --stdio")

    def test_start_sh_refuses_tcode_without_a_valid_deadline(self):
        for env in ({}, {"TC_DEADLINE_S": ""}, {"TC_DEADLINE_S": "0"}, {"TC_DEADLINE_S": "30m"},
                    {"TC_DEADLINE_S": "60", "TC_KILL_GRACE_S": "x"}):
            with self.subTest(env=env):
                proc = self.start_sh(env)
                self.assertEqual(proc.returncode, 64, proc.stdout + proc.stderr)
                self.assertEqual(proc.stdout, "", "nothing started")
                self.assertIn("TC_", proc.stderr)

    def test_start_sh_runs_an_explicit_command_under_a_deadline_only_when_one_is_set(self):
        self.assertEqual(self.start_sh({}, "tcode", "--version").stdout.strip(), "tcode --version")
        proc = self.start_sh({"TC_DEADLINE_S": "5"}, "tcode", "--version")
        self.assertEqual(proc.stdout.strip(), f"timeout -k {nodes.KILL_GRACE_S} 5 tcode --version")


class UnreachableEvoTests(unittest.TestCase):
    """(c) a node that does not answer still gets a stop record and metrics; `tc-run cleanup` proves it later."""

    def setUp(self):
        self.tmp = tmpdir(self, "tcu")
        self.runs = self.tmp / "runs"
        self.runs.mkdir()
        bin_dir = self.tmp / "bin"
        bin_dir.mkdir()
        (bin_dir / "ssh").symlink_to(HERE / "fake_bin" / "ssh")
        self.evo = self.tmp / "evo.json"
        self.ssh_log = self.tmp / "ssh.log"
        self.env = {"PATH": f"{bin_dir}:{os.environ['PATH']}", "TC_RUNS_DIR": str(self.runs),
                    "FAKE_PYTHON": sys.executable, "FAKE_SSH_PROGRAM": str(FAKE_SSH),
                    "FAKE_NODE_STATE": str(self.evo), "FAKE_SSH_LOG": str(self.ssh_log)}
        patch_env = mock.patch.dict(os.environ, self.env)
        patch_env.start()
        self.addCleanup(patch_env.stop)

    def evo_has(self, *items):
        self.evo.write_text(json.dumps({"containers": [{"name": n, "run": r} for n, r in items], "volumes": []}))

    def agent(self, run_id=RUN_ID):
        rd = RunDir(self.runs / run_id)
        rd.create()
        state = evo_state(run_id=run_id, container=f"tc-{run_id}", session_id="s1", node_status="active",
                          tasks=[{"text": "t", "started": now_iso(), "ended": None, "status": "running"}])
        rd.save(state)
        agent = Agent(rd)
        agent.pipe = FakePipe()
        return agent

    def stop_unreachable(self, mode):
        os.environ["FAKE_SSH_MODE"] = mode
        agent = self.agent()
        start = time.monotonic()
        # The short limit is for the unreachable phase only: a loaded host can pass it on a fake ssh that answers.
        with redirect_stdout(io.StringIO()), mock.patch.object(nodes, "NODE_CMD_TIMEOUT_S", 0.5):
            record = stops.end_run(agent, "deadline", "deadline of 1800 s reached")
        self.assertLess(time.monotonic() - start, UNREACHABLE_BOUND_S)
        return agent, record

    def assert_unproven(self, agent, record):
        self.assertEqual(record["cleanup"], "unproven")
        on_disk = json.loads(agent.rd.run_json.read_text())
        self.assertEqual(on_disk["stop"]["by"], "deadline")
        self.assertEqual(on_disk["stop"]["cleanup"], "unproven")
        self.assertEqual(on_disk["cleanup"]["result"], "unproven")
        self.assertEqual(on_disk["node_status"], "failed")
        doc = json.loads(agent.rd.metrics.read_text())
        self.assertEqual(metrics.validate(doc), [])
        self.assertEqual(doc["run"]["node"]["status"], "failed")
        self.assertEqual(doc["teardown"], {"result": "failed", "leftover": "unknown"})
        self.assertIs(doc["cost"]["is_final"], False)
        extra = json.loads((agent.rd.path / "measurements.json").read_text())
        self.assertEqual(extra["cleanup"]["result"], "unproven")
        self.assertEqual(measurements.validate(extra), [])

    def test_hanging_ssh_still_writes_the_stop_record_and_metrics_and_marks_cleanup_unproven(self):
        os.environ["FAKE_SSH_HANG_S"] = "70"
        self.assert_unproven(*self.stop_unreachable("hang"))

    def test_ssh_that_cannot_connect_marks_cleanup_unproven(self):
        self.assert_unproven(*self.stop_unreachable("down"))

    def test_stop_with_no_agent_on_an_unreachable_evo_rewrites_metrics_with_a_failed_teardown(self):
        """#14140: `tc-run stop` with no ctl socket and node down records what end_run records."""
        os.environ["FAKE_SSH_MODE"] = "down"
        rd = RunDir(self.runs / RUN_ID)
        rd.create()
        state = evo_state(session_id="s1", node_status="active",
                          tasks=[{"text": "t", "started": now_iso(), "ended": None, "status": "running"}])
        rd.save(state)
        metrics.write(rd, state, [], None)                       # the metrics of the live run, before the stop
        self.assertFalse(rd.ctl_sock.exists())
        out = io.StringIO()
        with redirect_stdout(out), mock.patch("sys.stderr", io.StringIO()):
            rc = cli.main(["stop", RUN_ID])
        self.assertEqual(rc, 1, out.getvalue())                  # #14479: the task's work is lost
        self.assertIn("work=FAILED: ", out.getvalue())
        on_disk = json.loads(rd.run_json.read_text())
        self.assertEqual(on_disk["stop"]["cleanup"], "unproven")
        self.assertEqual(on_disk["teardown"]["result"], "failed")
        self.assertIsNotNone(on_disk["times"]["ended"])
        doc = json.loads(rd.metrics.read_text())
        self.assertEqual(metrics.validate(doc), [])
        self.assertEqual(doc["teardown"], {"result": "failed", "leftover": "unknown"})
        self.assertEqual(doc["run"]["node"]["status"], "failed")
        extra = json.loads((rd.path / "measurements.json").read_text())
        self.assertEqual(extra["cleanup"]["result"], "unproven")

    # -- #14140: the no-agent stop ends only this run's own tunnel ssh ---------
    def process(self, argv, executable=None):
        """A live process the test owns; `executable` lets argv[0] read `ssh` as a real tunnel's does."""
        proc = subprocess.Popen(argv, executable=executable, start_new_session=True,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        def reap():
            try:
                os.killpg(proc.pid, 9)          # its own group: bash and the sleep it started
            except ProcessLookupError:
                pass
            proc.wait(5)

        self.addCleanup(reap)
        time.sleep(0.2)
        self.assertIsNone(proc.poll())
        return proc

    def fake_tunnel(self, socket):
        """Shows in `ps` as `ssh ... -R <socket>:127.0.0.1:8711 node.example.invalid`; it is bash running `sleep`."""
        return self.process(["ssh", "-c", "sleep 60; :", "tunnel", "-N", "-T", "-R", f"{socket}:127.0.0.1:8711",
                             "--", "node.example.invalid"], executable="/bin/bash")

    def stop_no_agent(self, run_id, tunnel):
        os.environ["FAKE_SSH_MODE"] = "evo"
        self.evo_has()
        rd = RunDir(self.runs / run_id)
        rd.create()
        rd.save(evo_state(run_id=run_id, container=f"tc-{run_id}", session_id="s1", node_status="active",
                          model="fake-upstream", evo_dir=f"/home/agent/tc-runs/{run_id}", tunnel_pid=tunnel.pid,
                          **ended_signer()))
        err = io.StringIO()
        with redirect_stdout(io.StringIO()), mock.patch("sys.stderr", err):
            self.assertEqual(cli.main(["stop", run_id]), 0)
        return err.getvalue()

    def test_no_agent_stop_leaves_a_foreign_process_on_the_recorded_tunnel_pid_running(self):
        foreign = {"sleep": lambda: self.process(["sleep", "60"]),
                   "another run's tunnel": lambda: self.fake_tunnel("/home/agent/tc-runs/r20261223-230000-ffff/signer.sock")}
        for n, (what, make) in enumerate(foreign.items()):
            with self.subTest(foreign=what):
                proc = make()
                err = self.stop_no_agent(f"r20261223-230000-abc{n}", proc)
                time.sleep(0.3)
                self.assertIsNone(proc.poll(), f"tc-run stop killed {what} (pid {proc.pid})")
                self.assertIn(f"tunnel pid {proc.pid} left running", err)

    def test_no_agent_stop_ends_this_runs_own_tunnel(self):
        run_id = "r20261223-230000-abce"
        tunnel = self.fake_tunnel(f"/home/agent/tc-runs/{run_id}/signer.sock")
        err = self.stop_no_agent(run_id, tunnel)
        self.assertIsNotNone(tunnel.wait(5), "the run's own tunnel ssh is ended")
        self.assertNotIn("left running", err)

    def gone_before_the_signal(self):
        """`os.kill` where the pid answers the liveness probe and `ps`, then has exited at the SIGTERM."""
        def kill(pid, sig):
            if sig == signal.SIGTERM:
                raise ProcessLookupError(3, "No such process")

        for patch in (mock.patch.object(os, "kill", side_effect=kill),
                      mock.patch.object(ops, "not_this_runs_tunnel", return_value=None)):
            patch.start()
            self.addCleanup(patch.stop)

    def tunnelled_run(self):
        rd = RunDir(self.runs / RUN_ID)
        rd.create()
        state = evo_state(session_id="s1", node_status="active", model="fake-upstream",
                          evo_dir=f"/home/agent/tc-runs/{RUN_ID}", tunnel_pid=4242, **ended_signer())
        rd.save(state)
        return rd, state

    def test_no_agent_stop_records_the_stop_when_the_tunnel_pid_exits_before_the_signal(self):
        os.environ["FAKE_SSH_MODE"] = "evo"
        self.evo_has((f"tc-{RUN_ID}", RUN_ID))
        rd, _ = self.tunnelled_run()
        self.gone_before_the_signal()
        with redirect_stdout(io.StringIO()), mock.patch("sys.stderr", io.StringIO()):
            self.assertEqual(cli.main(["stop", RUN_ID]), 0)
        self.assertEqual(json.loads(rd.run_json.read_text())["stop"]["cleanup"], "clean")
        self.assertEqual(metrics.validate(json.loads(rd.metrics.read_text())), [])
        self.assertEqual(json.loads(self.evo.read_text())["containers"], [])

    def test_teardown_removes_the_node_when_the_tunnel_pid_exits_before_the_signal(self):
        rd, state = self.tunnelled_run()
        self.gone_before_the_signal()
        node = mock.MagicMock()
        node.leftovers.return_value = []
        node.compute_usd.return_value = 0.0
        self.assertEqual(ops.teardown(state, rd, node), "clean")
        node.remove.assert_called_once_with()

    def cleanup(self, *args):
        out = io.StringIO()
        with redirect_stdout(out):
            rc = cli.main(["cleanup", *args])
        return rc, out.getvalue()

    def test_cleanup_removes_the_runs_leftovers_by_label_and_proves_it(self):
        agent, _ = self.stop_unreachable("down")
        other = "r20261223-230000-ffff"
        self.evo_has((f"tc-{RUN_ID}", RUN_ID), (f"tc-{RUN_ID}-fwd", RUN_ID), (f"tc-{other}", other))
        os.environ["FAKE_SSH_MODE"] = "evo"
        rc, out = self.cleanup(RUN_ID)
        self.assertEqual((rc, "work=FAILED: " in out), (1, True), out)      # #14479: the task's work is lost
        self.assertIn(f"removed: container tc-{RUN_ID}, container tc-{RUN_ID}-fwd", out)
        self.assertIn("left: none", out)
        self.assertIn("cleanup:clean", out)
        left = json.loads(self.evo.read_text())["containers"]
        self.assertEqual([c["name"] for c in left], [f"tc-{other}"], "another run's container is not touched")
        on_disk = json.loads(agent.rd.run_json.read_text())
        self.assertEqual(on_disk["cleanup"]["result"], "clean")
        self.assertEqual(on_disk["cleanup"]["by"], "tc-run cleanup")
        self.assertEqual(on_disk["stop"]["cleanup"], "unproven", "the stop record keeps what was known then")
        doc = json.loads(agent.rd.metrics.read_text())
        self.assertEqual(doc["teardown"], {"result": "failed", "leftover": "unknown"})
        self.assertEqual(doc["run"]["node"]["status"], "failed")

    def test_cleanup_all_removes_every_labelled_leftover_and_marks_unproven_runs_clean(self):
        agent, _ = self.stop_unreachable("down")
        other = "r20261223-230000-ffff"
        self.evo_has((f"tc-{RUN_ID}-fwd", RUN_ID), (f"tc-{other}", other), (f"tc-{other}-test", other))
        os.environ["FAKE_SSH_MODE"] = "evo"
        rc, out = self.cleanup("--all")
        self.assertEqual(rc, 0, out)
        self.assertIn(f"removed: container tc-{RUN_ID}-fwd, container tc-{other}, container tc-{other}-test", out)
        self.assertIn("left: none", out)
        self.assertEqual(json.loads(self.evo.read_text())["containers"], [])
        self.assertEqual(json.loads(agent.rd.run_json.read_text())["cleanup"]["result"], "clean")

    def test_cleanup_all_cuts_a_dead_agents_tunnel_before_the_removal(self):
        tunnel = self.fake_tunnel(f"/home/agent/tc-runs/{RUN_ID}/signer.sock")
        os.environ["FAKE_SSH_MODE"] = "evo"
        self.evo_has((f"tc-{RUN_ID}", RUN_ID))
        rd = RunDir(self.runs / RUN_ID)
        rd.create()
        rd.save(evo_state(model="fake-upstream", evo_dir=f"/home/agent/tc-runs/{RUN_ID}", tunnel_pid=tunnel.pid, **ended_signer()))
        real, ended = nodes.EvoNode.remove_labelled, []

        def remove(node, run_id):
            ended.append(tunnel.wait(5) is not None)    # raises when the tunnel still lives
            return real(node, run_id)

        with mock.patch.object(nodes.EvoNode, "remove_labelled", remove):
            rc, out = self.cleanup("--all")
        self.assertEqual((rc, ended), (0, [True]), out)

    def test_cleanup_on_a_still_unreachable_evo_reports_unproven(self):
        self.stop_unreachable("down")
        rc, out = self.cleanup(RUN_ID)
        self.assertEqual(rc, 1)
        self.assertIn("cleanup:unproven", out)


class HostKeyTests(unittest.TestCase):
    """#14140: every ssh the driver starts refuses an unknown or changed node host key, whatever ~/.ssh/config says."""

    def required(self):
        """#14140: refuse an unknown or changed key, and trust only the pinned file (no ~/.ssh, no global)."""
        return [("-o", "StrictHostKeyChecking=yes"), ("-o", "UpdateHostKeys=no"),
                ("-o", f"UserKnownHostsFile={os.environ['TC_KNOWN_HOSTS']}"),
                ("-o", "GlobalKnownHostsFile=/dev/null"), ("-o", "KnownHostsCommand=none")]

    @staticmethod
    def operations(node, tunnel):
        """Every node operation that starts an ssh, in run order."""
        return [("prepare_link", node.prepare_link), ("spawn_tunnel", node.spawn_tunnel),
                ("wait_socket", lambda: node.wait_socket(tunnel, limit_s=0.2)),
                ("spawn_forwarder", node.spawn_forwarder), ("spawn_serve", node.spawn_serve),
                ("shell", lambda: node.shell("true")), ("run_test", lambda: node.run_test(b"", "true", 5)),
                ("remove_test", node.remove_test), ("sample", node.sample), ("remove", node.remove), ("leftovers", node.leftovers),
                ("remove_labelled run", lambda: node.remove_labelled(RUN_ID)),
                ("remove_labelled all", lambda: node.remove_labelled(None)), ("clear_link", node.clear_link)]

    def faked_processes(self):
        """`subprocess.run` / `Popen` stand-ins in nodes.py; each argv they are handed is appended to the list."""
        seen = []

        def run(argv, **kw):
            seen.append(list(argv))
            return subprocess.CompletedProcess(argv, 0, b"/home/agent", b"")

        def popen(argv, **kw):
            seen.append(list(argv))
            proc = mock.MagicMock()
            proc.poll.return_value = None
            proc.communicate.return_value, proc.returncode = (b"/home/agent", b""), 0      # #14192: `gate.run` uses Popen
            return proc

        return seen, mock.patch.object(nodes.subprocess, "run", run), mock.patch.object(nodes.subprocess, "Popen", popen)

    def link_node(self, rd, test_image=None, evo_dir=None):
        return nodes.make_node(evo_state(model="fake-upstream", signer_url="http://127.0.0.1:8711", signer_port=8711,
                                         fwd_image="fwd:1", test_image=test_image, evo_dir=evo_dir), rd)

    def every_ssh_argv(self):
        """Run every node operation with process creation faked; return each ssh argv it built."""
        seen, run, popen = self.faked_processes()
        rd = RunDir(tmpdir(self, "tch") / "run")
        rd.create()
        for test_image in (None, "test:1"):
            node = self.link_node(rd, test_image)
            with run, popen:
                tunnel = node.spawn_tunnel()
                for what, op in self.operations(node, tunnel):
                    if what == "run_test" and test_image is None:       # #14140: no container, no test and no ssh
                        with self.assertRaisesRegex(nodes.NodeError, "--test-image"):
                            op()
                        continue
                    op()
        return [a for a in seen if a and a[0] == "ssh"]

    def test_every_ssh_argv_refuses_an_unknown_or_changed_host_key(self):
        argvs = self.every_ssh_argv()
        self.assertGreaterEqual(len(argvs), 15, "every operation was reached")
        required = self.required()
        for argv in argvs:
            with self.subTest(argv=argv[:-1]):
                pairs = list(zip(argv, argv[1:]))
                for pair in required:
                    self.assertIn(pair, pairs)
                host = argv.index("node.example.invalid")
                self.assertEqual(argv[host - 1], "--", "ssh reads no option from the host or after it")
                for pair in required:
                    self.assertLess(pairs.index(pair), host, "the option comes before the host")
                text = " ".join(argv[:host])
                for loose in ("StrictHostKeyChecking=no", "accept-new", "UserKnownHostsFile=/dev/null",
                              "UserKnownHostsFile=none"):
                    self.assertNotIn(loose, text)

    def test_a_missing_or_empty_pinned_host_key_file_refuses_every_ssh_before_any_process_starts(self):
        """#14140: fail closed; without the pinned file no ssh is started, not even to read the node's $HOME."""
        tmp = tmpdir(self, "tcp")
        (tmp / "empty").write_text("")
        (tmp / "blank").write_text("\n# no key yet\n   \n")
        (tmp / "with space").write_text(open(os.environ["TC_KNOWN_HOSTS"]).read())
        rd = RunDir(tmp / "run")
        rd.create()
        for name in ("missing", "empty", "blank", "with space"):
            for evo_dir in (None, f"/home/agent/tc-runs/{RUN_ID}"):
                node = self.link_node(rd, "test:1", evo_dir)
                with self.subTest(file=name, evo_dir=evo_dir), mock.patch.dict(os.environ,
                                                                             {"TC_KNOWN_HOSTS": str(tmp / name)}):
                    seen, run, popen = self.faked_processes()
                    with run, popen:
                        for what, op in self.operations(node, mock.MagicMock()):
                            if what == "clear_link" and evo_dir is None:
                                continue            # no node directory recorded: it starts no ssh at all
                            with self.assertRaisesRegex(nodes.NodeError, "TC_KNOWN_HOSTS", msg=what):
                                op()
                    self.assertEqual(seen, [], "no process was started")
                    with self.assertRaisesRegex(cli.UsageError, "TC_KNOWN_HOSTS"):
                        cli.new_state(start_args(), RUN_ID)

    def test_the_pinned_host_key_file_defaults_under_the_users_config_dir(self):
        env = {k: v for k, v in os.environ.items() if k != "TC_KNOWN_HOSTS"}
        with mock.patch.dict(os.environ, env, clear=True):
            self.assertEqual(nodes.known_hosts_path(),
                             os.path.expanduser("~/.config/trusty-cloud/known_hosts.evo"))

    def test_an_unset_node_host_refuses_every_ssh_and_the_start(self):
        """#14140: `TC_NODE_HOST` has no default; unset or empty starts no process and no run."""
        rd = RunDir(tmpdir(self, "tcn") / "run")
        rd.create()
        for value in (None, ""):
            env = {k: v for k, v in os.environ.items() if k != "TC_NODE_HOST"}
            if value is not None:
                env["TC_NODE_HOST"] = value
            node = self.link_node(rd, "test:1", f"/home/agent/tc-runs/{RUN_ID}")
            with self.subTest(value=value), mock.patch.dict(os.environ, env, clear=True):
                seen, run, popen = self.faked_processes()
                with run, popen:
                    for what, op in self.operations(node, mock.MagicMock()):
                        with self.assertRaisesRegex(nodes.NodeError, "TC_NODE_HOST", msg=what):
                            op()
                self.assertEqual(seen, [], "no process was started")
                with self.assertRaisesRegex(cli.UsageError, "TC_NODE_HOST"):
                    cli.new_state(start_args(), RUN_ID)

    def test_a_node_host_ssh_would_read_as_an_option_or_two_words_starts_no_process(self):
        """#14140: `TC_NODE_HOST` must be a plain host; an option, such as ProxyCommand, never reaches ssh."""
        rd = RunDir(tmpdir(self, "tco") / "run")
        rd.create()
        for value in ("-oProxyCommand=x", "a b", "-F/dev/null", "-Jjump", "node.example.invalid\n"):
            node = self.link_node(rd, "test:1", f"/home/agent/tc-runs/{RUN_ID}")
            with self.subTest(value=value), mock.patch.dict(os.environ, {"TC_NODE_HOST": value}):
                seen, run, popen = self.faked_processes()
                with run, popen:
                    for what, op in self.operations(node, mock.MagicMock()):
                        with self.assertRaisesRegex(nodes.NodeError, "TC_NODE_HOST", msg=what):
                            op()
                self.assertEqual(seen, [], "no process was started")
                with self.assertRaisesRegex(cli.UsageError, "TC_NODE_HOST"):
                    cli.new_state(start_args(), RUN_ID)

    def test_readme_runs_every_operator_ssh_with_the_pinned_host_key_options(self):
        """#14140: an operator `ssh` in README.md trusts only the pinned file, as the driver does."""
        text = README_MD.read_text()
        self.assertNotRegex(text, r'(?m)\bssh "?\$\{?TC_NODE_HOST', "no plain `ssh $TC_NODE_HOST`")
        defs = [ln for ln in text.splitlines() if re.match(r"\s*evo\(\) \{", ln)]
        self.assertEqual(len(defs), 1, "one `evo()` helper runs every operator ssh")
        for opt in ("StrictHostKeyChecking=yes", "UpdateHostKeys=no", 'UserKnownHostsFile="$TC_KNOWN_HOSTS"',
                    "GlobalKnownHostsFile=/dev/null", "KnownHostsCommand=none", "BatchMode=yes"):
            self.assertIn(f"-o {opt}", defs[0])
        self.assertIn(' -- "$TC_NODE_HOST" "$@"', defs[0], "ssh reads no option from the host or after it")
        self.assertNotRegex(text, r"ssh-keyscan[^\n]*TC_KNOWN_HOSTS", "keyscan output is a candidate, never the pin")
        self.assertIn("ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub", text, "the fingerprint is read at the node")
        installs = [ln for ln in text.splitlines() if re.search(r"\binstall\b.*TC_KNOWN_HOSTS", ln)]
        self.assertEqual(len(installs), 1, "one line installs the pin")
        self.assertRegex(installs[0], r'^\s*\[ -n "\$F" \] && .*ssh-keygen -lf "\$C".*= "\$F" \] && install -m 600',
                         "a scripted comparison guards the install; no bare install of the keyscan file")
        self.check_pin_block(text)

    def check_pin_block(self, text):
        """Run the doc's pin block on a made-up public key: only the matching fingerprint installs."""
        block = [b for b in re.findall(r"(?ms)^ *```bash\n(.*?)^ *```", text) if "install -m 600" in b]
        self.assertEqual(len(block), 1)
        blob = b"".join(len(part).to_bytes(4, "big") + part for part in (b"ssh-ed25519", bytes(range(32))))
        line = f"evo ssh-ed25519 {base64.b64encode(blob).decode()}\n"
        good = "SHA256:" + base64.b64encode(hashlib.sha256(blob).digest()).decode().rstrip("=")
        cases = (("match", good, line, True), ("mismatch", "SHA256:" + "A" * 43, line, False),
                 ("unedited placeholder", None, line, False), ("empty F, unreadable candidate", "", "junk\n", False),
                 ("empty F, empty candidate", "", "", False), ("two candidate lines", good, line * 2, False))
        for what, fingerprint, candidate, installed in cases:
            with self.subTest(case=what):
                tmp = tmpdir(self, "tcpin")
                (tmp / "candidate").write_text(candidate)
                script = block[0]
                if fingerprint is not None:
                    script, n = re.subn(r"(?m)^( *)F='[^']*'", rf"\1F='{fingerprint}'", script)
                    self.assertEqual(n, 1)
                pin = tmp / "cfg" / "known_hosts.evo"
                proc = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=30,
                                      env={**os.environ, "C": str(tmp / "candidate"), "TC_KNOWN_HOSTS": str(pin)})
                self.assertEqual(pin.exists(), installed, proc.stdout + proc.stderr)
                self.assertEqual("MISMATCH: stop and report" in proc.stdout, not installed)
                self.assertFalse((tmp / "candidate").exists(), "the candidate is removed either way")

    def test_only_the_node_builds_ssh_argvs(self):
        """No module but nodes.py starts ssh, so the check above covers every ssh the driver starts."""
        for path in sorted((ROOT / "tc_run").glob("*.py")):
            count = path.read_text().count('"ssh"')
            with self.subTest(file=path.name):
                self.assertEqual(count, 3 if path.name == "nodes.py" else 0)   # two argvs, one tunnel check


class CredentialIsolationTest(StopCase):
    """The credential is read on the Studio only: no node argv, env, log or run-dir file holds it (#14140)."""

    def test_the_credential_reaches_no_node_argv_env_log_or_run_file(self):
        from test_tc_signer import KEY_ID, SECRET, TOKEN

        agent = self.agent(self.signer_in_process())
        self.assertEqual(self.post()[0], 200)
        agent.handle({"op": "stop"})
        agent.stop.set()
        self.assert_ended(agent, "operator", upstream_calls=1)
        _, headers, _ = self.upstream.requests[0]
        self.assertIn(f"Credential={KEY_ID}/", headers["authorization"], "the call was signed on the Studio")
        evo = nodes.make_node({**agent.state, "node": "evo", "image": "img:1", "evo_dir": f"/h/tc-runs/{agent.node.run_id}",
                               "fwd_image": "fwd:1", "test_image": "test:1"}, agent.rd)
        argvs = [evo.serve_argv(), evo.forwarder_argv(), evo.tunnel_argv(), evo.test_argv()[0],
                 evo.exec_argv("true"), evo.clear_socket_argv()]
        texts = {"argv": json.dumps(argvs), "serve env": json.dumps(agent.node.serve_env() or {}),
                 "signer log": self.signer_log.read_text()}
        for path in sorted(p for p in agent.rd.path.rglob("*") if p.is_file()):
            texts[str(path.relative_to(agent.rd.path))] = path.read_bytes().decode(errors="replace")
        self.assertIn("run.json", texts)
        for name, text in texts.items():
            for secret in (KEY_ID, SECRET, TOKEN):
                self.assertNotIn(secret, text, f"{name} holds key material")


if __name__ == "__main__":
    unittest.main()
