"""Four trusty-cloud runs at once, offline: each owns its id, signer, port, sockets, run dir and ledger (#14140).

Why: the four stop checks can run on the node concurrently only if
each run is isolated, and every stop path removes only its own containers.
What: four fake-upstream runs registered at once (`cli.register`), each in
front of its own in-process signer on a port it bound itself (`--port 0`),
with `tests/fake_ssh.py` as `ssh` and a `docker` stand-in that refuses on
PATH. The tests assert distinct ids, signer ports, ctl and node socket paths,
run dirs and spend ledgers, then fire every stop path on one run and check
that the other three runs' containers and tunnels are untouched. No docker,
ssh or AWS call.
Test: this file.
"""
# #14140: concurrent-run isolation tests.

import http.client
import itertools
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from contextlib import redirect_stderr, redirect_stdout
from decimal import Decimal
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
for p in (ROOT, HERE, ROOT / "signer", ROOT / "signer" / "tests"):
    sys.path.insert(0, str(p))

import tc_signer  # noqa: E402
from tc_run import cli, nodes, stops  # noqa: E402
from tc_run import rundir  # noqa: E402
from tc_run.agent import Agent  # noqa: E402
from tc_run.rundir import RunDir  # noqa: E402
from pinned import pin_known_hosts  # noqa: E402
from test_stops import FakePipe  # noqa: E402
from test_tc_signer import ERGO, FakeBedrock, body, cred_json, utcnow  # noqa: E402

FAKE_SSH = HERE / "fake_ssh.py"
N = 4
RUN_ID_RE = re.compile(r"r\d{8}-\d{6}-[0-9a-f]+")
NODE_HOME = "/home/agent"


def setUpModule():
    unittest.addModuleCleanup(pin_known_hosts())


class ConcurrentRunsTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="tcc", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.runs = self.tmp / "runs"
        self.runs.mkdir()
        bin_dir = self.tmp / "bin"
        bin_dir.mkdir()
        self.docker_log = self.tmp / "docker.log"
        (bin_dir / "docker").write_text(f'#!/bin/sh\necho "$@" >> "{self.docker_log}"\nexit 97\n')
        (bin_dir / "docker").chmod(0o755)
        (bin_dir / "ssh").symlink_to(HERE / "fake_bin" / "ssh")
        self.evo = self.tmp / "evo.json"
        self.ssh_log = self.tmp / "ssh.log"
        env = mock.patch.dict(os.environ, {
            "PATH": f"{bin_dir}:{os.environ['PATH']}", "TC_RUNS_DIR": str(self.runs), "FAKE_SSH_MODE": "evo",
            "FAKE_PYTHON": sys.executable, "FAKE_SSH_PROGRAM": str(FAKE_SSH),
            "FAKE_NODE_STATE": str(self.evo), "FAKE_SSH_LOG": str(self.ssh_log), "FAKE_NODE_HOME": NODE_HOME})
        env.start()
        self.addCleanup(env.stop)
        self.signers = [self.signer(i) for i in range(N)]
        # #14626: these signers are threads of this process. Each start records a process that is gone, which gets no signal.
        olds = itertools.count(1000)
        known = mock.patch.object(cli, "identify", lambda state: {"pid": os.getpid(), "started": f"{next(olds)}-01-01T00:00:00Z", "why": None})
        known.start()
        self.addCleanup(known.stop)

    # -- fixtures ------------------------------------------------------------
    def signer(self, i):
        """A signer of its own, on a port it bound itself, with its own log (its spend ledger) and upstream."""
        upstream = FakeBedrock()
        self.addCleanup(upstream.server_close)
        self.addCleanup(upstream.shutdown)
        log = self.tmp / f"signer-{i}.jsonl"
        out = open(log, "a", encoding="utf-8")
        self.addCleanup(out.close)
        sig = tc_signer.Signer(tc_signer.read_credentials(cred_json(), utcnow()), port=0, budget=Decimal("3.00"),
                               deadline_s=600, upstream=("http", "127.0.0.1", upstream.server_address[1]), out=out)
        sig.start()
        self.addCleanup(sig.close, "test")
        return sig, upstream, log

    def args(self, i, *extra):
        return cli._parser().parse_args([
            "start", "--node", "evo", "--image", "trusty-cloud-node:0123456789ab", "--repo", "/tmp", "--sha",
            "HEAD", "--test-image", "test:1", "--task", f"task {i}", "--test", "true", "--model", "fake-upstream",
            "--signer-url", "http://127.0.0.1:8711", "--signer-log", str(self.signers[i][2]),
            "--fwd-image", "python:3.12-slim@sha256:" + "0" * 64, "--deadline-min", "30", *extra])

    def register_all(self):
        """`cli.register` for the four runs at once, as four `tc-run start` processes would."""
        out, errors, gate = [None] * N, [], threading.Barrier(N)

        def one(i):
            try:
                gate.wait()
                out[i] = cli.register(self.args(i))
            except Exception as exc:  # noqa: BLE001 - reported below
                errors.append(exc)

        threads = [threading.Thread(target=one, args=(i,)) for i in range(N)]
        for t in threads:
            t.start()
        for t in threads:
            t.join(30)
        self.assertEqual(errors, [])
        return out

    def evo_has_every_run(self, ids):
        items = [{"name": f"tc-{r}{s}", "run": r} for r in ids for s in ("", "-fwd", "-test")]
        self.evo.write_text(json.dumps({"containers": [*items, {"name": "unrelated", "run": None}],
                                        "volumes": []}))

    def on_evo(self):
        return sorted(c["name"] for c in json.loads(self.evo.read_text())["containers"])

    def sleeper(self, run_id):
        """#14140: a stand-in for run_id's tunnel ssh; `ps` shows `ssh ... -R <its signer.sock>:...`."""
        sock = f"{NODE_HOME}/tc-runs/{run_id}/signer.sock"
        proc = subprocess.Popen(["ssh", "-c", "sleep 60; :", "tunnel", "-N", "-R", f"{sock}:127.0.0.1:8711",
                                 "node.example.invalid"], executable="/bin/bash", start_new_session=True)

        def reap():
            try:
                os.killpg(proc.pid, 9)
            except ProcessLookupError:
                pass
            proc.wait(5)

        self.addCleanup(reap)
        return proc

    # -- isolation -----------------------------------------------------------
    def test_four_concurrent_runs_have_distinct_ids_ports_sockets_dirs_and_ledgers(self):
        regs = self.register_all()
        ids = [run_id for run_id, _, _ in regs]
        self.assertEqual(len(set(ids)), N, ids)
        for run_id in ids:
            self.assertRegex(run_id, RUN_ID_RE)
        ports = [state["signer_port"] for _, _, state in regs]
        self.assertEqual(ports, [s.port for s, _, _ in self.signers], "each run takes its own signer's port")
        self.assertEqual(len(set(ports)), N)
        self.assertNotIn(8711, ports, "no run falls back to the fixed default port")
        self.assertEqual(len({rd.path for _, rd, _ in regs}), N)
        self.assertEqual(len({rd.ctl_sock for _, rd, _ in regs}), N)
        self.assertEqual(len({state["signer_log"] for _, _, state in regs}), N)
        self.assertEqual(len({state["container"] for _, _, state in regs}), N)
        socks = []
        for run_id, rd, state in regs:
            node = nodes.make_node(state, rd)
            sock = node.socket_path()
            self.assertEqual(sock, f"/home/agent/tc-runs/{run_id}/signer.sock")
            self.assertIn("-R", node.tunnel_argv())
            self.assertEqual(node.tunnel_argv()[node.tunnel_argv().index("-R") + 1],
                             f"{sock}:127.0.0.1:{state['signer_port']}")
            socks.append(sock)
        self.assertEqual(len(set(socks)), N)
        # the spend ledger: a call through run 0's signer is charged to run 0 only
        sig0 = self.signers[0][0]
        conn = http.client.HTTPConnection("127.0.0.1", regs[0][2]["signer_port"], timeout=5)
        conn.request("POST", f"{ERGO}/converse", body(), {"content-type": "application/json"})
        self.assertEqual(conn.getresponse().status, 200)
        conn.close()
        self.assertGreater(sig0.budget.spent, 0)
        for i, (sig, upstream, log) in enumerate(self.signers):
            calls = [ln for ln in log.read_text().splitlines() if json.loads(ln).get("event") == "call"]
            with self.subTest(run=i):
                self.assertEqual(len(calls), 1 if i == 0 else 0)
                self.assertEqual(len(upstream.requests), 1 if i == 0 else 0)
                if i:
                    self.assertEqual(sig.budget.spent, 0)
        self.assertFalse(self.docker_log.exists(), "no docker ran on this Mac")

    def test_a_run_id_already_on_disk_is_never_shared(self):
        taken = "r20261223-230000-aaaa"
        RunDir.for_id(taken).create()
        with mock.patch.object(cli, "new_run_id", side_effect=[taken, taken, "r20261223-230000-bbbb"]):
            run_id, rd, _ = cli.register(self.args(0))
        self.assertEqual(run_id, "r20261223-230000-bbbb")
        with self.assertRaises(FileExistsError):
            rd.create()

    # -- ports and ledgers ---------------------------------------------------
    def test_the_signer_port_comes_from_the_signers_own_start_line(self):
        _, _, state = cli.register(self.args(1))
        self.assertEqual(state["signer_port"], self.signers[1][0].port)
        with self.assertRaisesRegex(cli.UsageError, "--signer-port"):
            cli.new_state(self.args(1, "--signer-port", "8711"), "r20261223-230000-cccc")
        self.assertEqual(cli.new_state(self.args(1, "--signer-port", str(self.signers[1][0].port)),
                                       "r20261223-230000-dddd")["signer_port"], self.signers[1][0].port)

    def test_a_second_run_on_a_signer_a_live_run_uses_is_refused(self):
        first, rd, _ = cli.register(self.args(2))
        with self.assertRaisesRegex(cli.UsageError, f"in use by run {first}"):
            cli.register(self.args(2))
        self.assertEqual(sorted(p.name for p in self.runs.iterdir()), [first], "the refused run left no dir")
        state = rd.load()
        state["stop"] = {"by": "operator", "reason": "test", "at": rundir.now_iso()}
        rd.save(state)
        second, _, _ = cli.register(self.args(2))
        self.assertNotEqual(second, first, "once the first run ended, its signer log is free")

    # -- every stop path touches only its own run ----------------------------
    def agents(self, regs):
        """An in-process agent per run, each holding a stand-in for the tunnel ssh it started."""
        self.tunnels = [self.sleeper(run_id) for run_id, _, _ in regs]
        out = []
        for (run_id, rd, state), tunnel in zip(regs, self.tunnels):
            state.update(session_id="s1", node_status="active", tunnel_pid=tunnel.pid,
                         evo_dir=f"{NODE_HOME}/tc-runs/{run_id}",     # set by prepare_link before the tunnel
                         tasks=[{"text": "t", "started": rundir.now_iso(), "ended": None, "status": "running"}])
            rd.save(state)
            agent = Agent(rd)
            agent.pipe, agent.tunnel = FakePipe(), tunnel
            out.append(agent)
        return out

    def assert_only(self, ids, target, step, mark):
        """After `step` on `ids[target]`: its containers gone, the others and `unrelated` untouched."""
        own = ids[target]
        want = sorted(["unrelated", *[f"tc-{r}{s}" for r in ids if r != own for s in ("", "-fwd", "-test")]])
        self.assertEqual(self.on_evo(), want, f"{step} on {own}")
        lines = self.ssh_log.read_text().splitlines()[mark:]
        named = {m for line in lines for m in RUN_ID_RE.findall(line)}
        self.assertEqual(named, {own}, f"{step}: every node command names {own} only")

    def test_every_stop_path_removes_only_its_own_runs_containers(self):
        regs = self.register_all()
        ids = [r for r, _, _ in regs]
        agents = self.agents(regs)
        pristine = [a.rd.load() for a in agents]
        paths = [("end_run deadline", 0), ("end_run tunnel", 1), ("end_run forwarder", 2), ("end_run signer", 3),
                 ("end_run operator", 0), ("tc-run stop", 1), ("tc-run cleanup", 2), ("tc-run teardown", 3)]
        sink = io.StringIO()
        for step, target in paths:
            with self.subTest(step=step, run=ids[target]):
                self.evo_has_every_run(ids)
                for i in range(N):
                    if self.tunnels[i].poll() is not None:
                        self.tunnels[i] = self.sleeper(ids[i])
                state = dict(pristine[target], tunnel_pid=self.tunnels[target].pid)
                rd = agents[target].rd
                rd.save(state)
                mark = len(self.ssh_log.read_text().splitlines()) if self.ssh_log.exists() else 0
                with redirect_stdout(sink), redirect_stderr(sink):
                    if step.startswith("end_run"):
                        agent = Agent(rd)
                        agent.pipe, agent.tunnel = FakePipe(), self.tunnels[target]
                        self.assertEqual(stops.end_run(agent, step.split()[1], "test")["cleanup"], "clean")
                    else:
                        rc = cli.main([step.split()[1], ids[target]])
                        self.assertEqual(rc, 1, sink.getvalue()[-2000:])        # #14479: the task's work is lost
                        self.assertEqual(rd.load()["cleanup"]["result"], "clean")
                self.assert_only(ids, target, step, mark)
                for i in range(N):
                    if i != target:
                        self.assertIsNone(self.tunnels[i].poll(), f"{step} ended run {ids[i]}'s tunnel")
                    else:                                  # #14192: cleanup cuts the link first, as every stop does
                        self.assertIsNotNone(self.tunnels[i].wait(5), f"{step} left its own tunnel running")
        self.assertFalse(self.docker_log.exists(), "no docker ran on this Mac")

    def test_four_stops_at_once_each_remove_their_own_containers(self):
        regs = self.register_all()
        ids = [r for r, _, _ in regs]
        agents = self.agents(regs)
        self.evo_has_every_run(ids)
        records, gate = [None] * N, threading.Barrier(N)

        def one(i, by):
            gate.wait()
            records[i] = stops.end_run(agents[i], by, "concurrent check")

        with redirect_stdout(io.StringIO()):
            threads = [threading.Thread(target=one, args=(i, by))
                       for i, by in enumerate(("deadline", "tunnel", "signer", "operator"))]
            for t in threads:
                t.start()
            for t in threads:
                t.join(60)
        self.assertEqual([r["cleanup"] for r in records], ["clean"] * N)
        self.assertEqual(self.on_evo(), ["unrelated"])
        removals = [ln for ln in self.ssh_log.read_text().splitlines() if " rm -f " in f" {ln} " and "docker" in ln]
        for line in removals:
            self.assertEqual(len(set(RUN_ID_RE.findall(line))), 1, line)
        for i, agent in enumerate(agents):
            on_disk = json.loads(agent.rd.run_json.read_text())
            self.assertEqual(on_disk["stop"]["by"], ("deadline", "tunnel", "signer", "operator")[i])
            self.assertIsNotNone(agent.tunnel.poll(), "each stop ended its own tunnel")


if __name__ == "__main__":
    unittest.main()
