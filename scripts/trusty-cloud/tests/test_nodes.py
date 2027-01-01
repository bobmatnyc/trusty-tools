"""Node argv and CLI refusals; nothing here runs ssh or docker (#14140).

Why: the node commands cannot run in tests, so their argv is checked
directly: the run label, the limits, the model env, and that no credential
reaches argv.
Test: this file.
"""
# #14140: node tests.

import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
TC_RUN = HERE.parent / "tc-run"
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))

from tc_run import nodes, rundir  # noqa: E402
from pinned import pin_known_hosts  # noqa: E402
from tc_run.rundir import RunDir, now_iso  # noqa: E402


def setUpModule():
    unittest.addModuleCleanup(pin_known_hosts())     # #14140: the driver refuses ssh without a pinned host key


def evo(**over):
    state = {"run_id": "r1", "node": "evo", "image": "trusty-cloud-node:0123456789ab", "model": "mock",
             "mock_mode": "echo", "signer_url": None, "region": "us-east-1", "cpus": "2",
             "memory": "4g", "test": "pytest -q", "test_image": None,
             # #14140: serve and sidecar argv carry the container's own deadline, from the run's start
             "deadline_s": 1800, "times": {"started": now_iso()}}
    state.update(over)
    return nodes.make_node(state, RunDir(Path("/nonexistent")))


def remote(argv):
    """The docker argv the remote shell sees."""
    assert argv[:2] == ["ssh", "-T"] and argv[-3:-1] == ["--", "node.example.invalid"]
    return shlex.split(argv[-1])


class EvoNodeTest(unittest.TestCase):
    def test_serve_runs_the_labelled_container_with_limits_and_mock(self):
        docker = remote(evo().serve_argv())
        self.assertEqual(docker[:5], ["docker", "--context", "rootless", "run", "-i"])
        for flag in (["--rm"], ["--name", "tc-r1"], ["--label", "trusty-cloud.run=r1"],
                     ["--cpus", "2"], ["--memory", "4g"], ["-e", "TCODE_MOCK_LLM=echo"],
                     ["-e", "TCODE_MOCK_RECORD=/home/agent/mock-requests.jsonl"]):
            joined = " ".join(docker)
            self.assertIn(" ".join(flag), joined)
        self.assertEqual(docker[-1], "trusty-cloud-node:0123456789ab")

    def test_every_node_kind_turns_the_periodic_compaction_off(self):
        """`TCODE_CADENCE_TURNS=0` reaches tcode for each node kind and model."""
        for model in ("mock", "live", "fake-upstream"):
            with self.subTest(node="evo", model=model):
                docker = remote(evo(model=model, signer_url="http://127.0.0.1:8787").serve_argv())
                env = [docker[i + 1] for i, a in enumerate(docker) if a == "-e"]
                self.assertEqual([e for e in env if e.startswith("TCODE_CADENCE")], ["TCODE_CADENCE_TURNS=0"])
            with self.subTest(node="local", model=model), \
                    mock.patch.dict(os.environ, {"TCODE_CADENCE_TURNS": "8", "KEPT": "yes"}):
                node = evo(node="local", model=model)
                self.addCleanup(node.remove)
                env = node.serve_env() or os.environ
                self.assertEqual(env.get("TCODE_CADENCE_TURNS"), "0")
                self.assertEqual("KEPT" in env, model != "mock", "only a mock run's env is cut")

    def test_live_passes_the_signer_url_and_only_dummy_keys(self):
        docker = remote(evo(model="live", signer_url="http://172.17.0.1:8787").serve_argv())
        env = [docker[i + 1] for i, a in enumerate(docker) if a == "-e"]
        self.assertIn("AWS_ENDPOINT_URL_BEDROCK_RUNTIME=http://172.17.0.1:8787", env)
        self.assertIn("AWS_ACCESS_KEY_ID=tc-dummy", env)
        self.assertIn("AWS_SECRET_ACCESS_KEY=tc-dummy", env)
        self.assertFalse(any(e.startswith(("AWS_SESSION_TOKEN", "AWS_PROFILE")) for e in env), env)
        self.assertFalse(any(e.startswith(("TCODE_MOCK_LLM", "TCODE_MOCK_RECORD")) for e in env), env)

    def test_test_step_uses_a_separate_container_when_given_an_image(self):
        argv, _ = evo(test_image="trusty-cloud-builder:1").test_argv()
        words = shlex.split(argv[-1])
        self.assertEqual(words[0], "TC_TEST=pytest -q")
        self.assertIn("tc-r1-test", words)
        self.assertIn("trusty-cloud-builder:1", words)
        self.assertNotIn("exec", words, "the test must not run in the coding container")

    def test_test_container_gets_the_run_limits_before_the_image(self):
        argv, _ = evo(test_image="trusty-cloud-builder:1").test_argv()
        words = shlex.split(argv[-1])
        options = words[:words.index("trusty-cloud-builder:1")]
        self.assertIn("--cpus 2", " ".join(options))
        self.assertIn("--memory 4g", " ".join(options))

    def test_every_container_start_logs_its_docker_argv_without_env_values(self):
        tmp = Path(tempfile.mkdtemp(prefix="tcl", dir="/tmp"))
        self.addCleanup(shutil.rmtree, tmp, True)
        node = live(test_image="trusty-cloud-builder:1")
        node.run_dir = RunDir(tmp)
        node.run = lambda argv, *a, **k: subprocess.CompletedProcess(argv, 0, b"", b"")
        with mock.patch.object(nodes.subprocess, "Popen") as popen:
            node.spawn_serve()
            node.spawn_forwarder()
        node.run_test(b"", "TOKEN=hunter2 pytest", 1)
        lines = [json.loads(line) for line in (tmp / "node.argv.log").read_text().splitlines()]
        self.assertEqual([a[a.index("--name") + 1] for a in lines],
                         [node.container, f"{node.container}-fwd", f"{node.container}-test"])
        started = [remote(c.args[0]) for c in popen.call_args_list]
        self.assertEqual([len(a) for a in lines[:2]], [len(a) for a in started])
        env = [a[i + 1] for a in lines for i, word in enumerate(a) if word == "-e"]
        self.assertIn("AWS_SECRET_ACCESS_KEY", env)
        self.assertIn("TC_TEST", env)
        self.assertFalse([e for e in env if "=" in e], env)
        text = (tmp / "node.argv.log").read_text()
        self.assertNotIn(nodes.DUMMY_KEY, text)
        self.assertNotIn("hunter2", text)

    def test_test_step_without_an_image_is_refused_never_a_scratch_checkout_over_ssh(self):
        for image in (None, ""):
            with self.subTest(image=image), self.assertRaisesRegex(nodes.NodeError, "--test-image"):
                evo(test_image=image).test_argv()

    def test_sample_parses_stats_and_cgroup_throttling(self):
        text = ("12.50%|45.6MiB / 1GiB\n---\nusage_usec 10\nnr_periods 40\nnr_throttled 3\n"
                "throttled_usec 9100\nmemory_peak 52428800\n")
        self.assertEqual(nodes.parse_sample(text), {
            "cpu_pct": 12.5, "mem_bytes": int(45.6 * 1024**2), "mem_limit_bytes": 1024**3,
            "nr_periods": 40, "nr_throttled": 3, "throttled_usec": 9100, "memory_peak": 52428800})

    def test_sample_not_measured_is_none(self):
        self.assertIsNone(nodes.parse_sample("Error: No such container\n---\n"))


def live(run_id="r20261223-220000-abcd", **over):
    """A live node whose node directory is already resolved, so no ssh call is needed."""
    return evo(run_id=run_id, model="live", signer_url="http://127.0.0.1:8711", signer_port=8711,
               fwd_image="python:3.12-slim@sha256:" + "0" * 64, fwd_idle_s=300.0,
               evo_dir=f"/home/user/tc-runs/{run_id}", **over)


class LinkTest(unittest.TestCase):
    """The signer link on the node: per-run socket path, stale-socket cleanup, tunnel and sidecar argv (#14140)."""

    def test_stale_socket_cleanup_removes_only_this_runs_own_path(self):
        a, b = live("r20261223-220000-aaaa"), live("r20261223-220000-bbbb")
        argv_a = remote(a.clear_socket_argv())
        self.assertEqual(argv_a, ["rm", "-f", "--", "/home/user/tc-runs/r20261223-220000-aaaa/signer.sock"])
        self.assertFalse(any(ch in arg for arg in argv_a for ch in "*?[]{}~$"), "no glob or expansion")
        self.assertNotIn("r20261223-220000-bbbb", " ".join(argv_a), "never another run's path")
        self.assertNotEqual(a.socket_path(), b.socket_path())
        self.assertIn(a.socket_path(), a.tunnel_argv()[a.tunnel_argv().index("-R") + 1])

    def test_run_directory_outside_tc_runs_is_refused(self):
        for bad in ("/home/user/tc-runs/*", "/home/user/tc-runs/../r1", "/home/user/other/r1", "home/user/tc-runs/r1",
                    "/home/user/tc-runs/r1 x"):
            with self.subTest(bad=bad), self.assertRaises(nodes.NodeError):
                evo(run_id="r1", model="live", evo_dir=bad).socket_path()

    def test_tunnel_is_the_studio_side_ssh_with_forward_failure_and_keepalive(self):
        argv = live().tunnel_argv()
        self.assertEqual(argv[0], "ssh")
        folder = "/home/user/tc-runs/r20261223-220000-abcd"
        self.assertEqual(argv[-3:-1], ["--", "node.example.invalid"])
        limit_s = int(re.search(r"timeout (\d+) cat", argv[-1])[1])            # #14692
        self.assertEqual(argv[-1], rundir.tunnel_text(folder, limit_s))
        self.assertAlmostEqual(limit_s, nodes.container_deadline_s(live().state) + 20, delta=2)
        for opt in ("ExitOnForwardFailure=yes", "ServerAliveInterval=5", "ServerAliveCountMax=3", "ControlMaster=no", "ControlPath=none"):
            self.assertIn(opt, argv)
        self.assertNotIn("-N", argv)
        self.assertEqual(argv[argv.index("-R") + 1], f"{folder}/signer.sock:127.0.0.1:8711")

    def test_the_tunnel_gets_a_pipe_that_only_this_process_holds(self):
        """#14692: with /dev/null the tunnel would end at once; a pipe that a child inherits would keep it after a crash."""
        node = live()
        node.run_dir = mock.Mock(path=Path(self.enterContext(tempfile.TemporaryDirectory())))
        node.tunnel_argv = lambda: ["cat"]
        proc = node.spawn_tunnel()
        self.addCleanup(proc.wait)
        self.addCleanup(proc.stdin.close)
        self.assertIsNone(proc.poll())
        self.assertFalse(os.get_inheritable(proc.stdin.fileno()))
        other = nodes.gate.start(["sleep", "30"])
        self.addCleanup(other.wait)
        self.addCleanup(other.kill)
        proc.stdin.close()
        self.assertEqual(proc.wait(5), 0)

    def test_sidecar_runs_the_forwarder_as_root_in_the_coders_netns_with_only_the_socket_dir(self):
        node = live()
        argv = remote(node.forwarder_argv())
        self.assertEqual(argv[argv.index("--network") + 1], "container:tc-r20261223-220000-abcd")
        self.assertEqual(argv[argv.index("--user") + 1], "0:0")
        mounts = [argv[i + 1] for i, a in enumerate(argv) if a in ("-v", "--volume", "--mount")]
        self.assertEqual(mounts, ["type=bind,src=/home/user/tc-runs/r20261223-220000-abcd,dst=/run/tc-signer"])
        self.assertIn(f"{nodes.RUN_LABEL}=r20261223-220000-abcd", argv)
        self.assertEqual(argv[-6:], ["--socket", "/run/tc-signer/signer.sock", "--port", "8711",
                                     "--idle-timeout", "300.0"])
        coder = remote(node.serve_argv())
        self.assertNotIn("-v", coder, "the coding container has no socket mount")
        self.assertNotIn("--user", coder, "the coding container keeps its image user tc")

    def test_remove_takes_the_coder_the_sidecar_and_the_test_container(self):
        calls = []
        node = live()
        node.run = lambda argv, *a, **k: calls.append(remote(argv)) or subprocess.CompletedProcess(argv, 0, b"", b"")
        node.remove()
        self.assertEqual([c[-5:] for c in calls], [["rm", "-f", "tc-r20261223-220000-abcd", "tc-r20261223-220000-abcd-fwd",
                                                    "tc-r20261223-220000-abcd-test"]])


class LiveFilesTest(unittest.TestCase):
    """The live run's task files and the test-image build guard (#14140). No docker runs: build.sh refuses first."""

    def test_task_and_steer_files_reach_the_driver_verbatim(self):
        from tc_run import cli

        task = cli.read_text(None, str(HERE.parent / "live-run" / "task.txt"), "task")
        self.assertIn('`block[block["type"]]["rich_text"]`', task)
        self.assertIn('joined with "\\n".', task, "the two characters backslash and n, not a newline")
        self.assertNotIn("\n", task)
        steer = cli.read_text(None, str(HERE.parent / "live-run" / "steer.txt"), "text")
        self.assertTrue(steer.startswith('Also include nested blocks: if a block has a "children" list'))
        self.assertTrue(steer.endswith("Add a test with two levels of nesting."))

    def test_test_image_build_refuses_the_placeholder_and_an_unpinned_base(self):
        build = HERE.parent / "test-image" / "build.sh"
        tmp = Path(tempfile.mkdtemp(prefix="tci", dir="/tmp"))
        self.addCleanup(shutil.rmtree, tmp, True)
        shutil.copy(build, tmp / "build.sh")
        # #14140: only a temp Dockerfile; the committed one is pinned, so building it would run docker.
        for base, why in (("python:3.12-slim@sha256:REPLACE_WITH_DIGEST", "still the placeholder"),
                          ("python:3.12-slim", "not python:3.12[.N]-slim pinned by a sha256 digest")):
            with self.subTest(base=base):
                (tmp / "Dockerfile").write_text(f"FROM {base}\n")
                proc = subprocess.run(["bash", str(tmp / "build.sh")], capture_output=True, text=True, timeout=30)
                self.assertEqual(proc.returncode, 2, proc.stderr)
                self.assertIn(why, proc.stderr)


class PinnedTreeTest(unittest.TestCase):
    """#14139: the test step tests exactly the pinned SHA plus the patch, on the local node with real git."""

    def git(self, cwd, *args):
        return subprocess.run(["git", "-C", str(cwd), "-c", "user.name=t", "-c", "user.email=t@invalid",
                               "-c", "commit.gpgsign=false", *args],
                              capture_output=True, check=True).stdout.decode().strip()

    def test_tracked_files_that_match_gitignore_reach_the_tested_tree(self):
        from tc_run import ops, recovery

        tmp = Path(tempfile.mkdtemp(prefix="tcpin", dir="/tmp"))
        self.addCleanup(shutil.rmtree, tmp, True)
        repo = tmp / "repo"
        repo.mkdir()
        self.git(repo, "init", "-q")
        (repo / ".gitignore").write_text("*.log\n")
        (repo / "kept.log").write_text("tracked although ignored\n")
        (repo / "a.txt").write_text("a\n")
        self.git(repo, "add", "-f", ".gitignore", "kept.log", "a.txt")
        self.git(repo, "commit", "-q", "-m", "base")
        st = {"run_id": "r1", "node": "local", "repo": str(repo), "sha": "HEAD", "test": "true",
              "times": {"started": now_iso()}}
        node = nodes.make_node(st, RunDir(tmp / "run"))
        ops.prepare_source(st, node.run_dir)
        Path(node.workdir).mkdir(parents=True)
        ops.checkout(st, node.run_dir, node)
        self.assertEqual(st["checkout_tree"], st["base_tree"], "control: the checkout is the pinned tree")
        (Path(node.workdir) / "kept.log").write_text("changed by the coder\n")
        (Path(node.workdir) / "b.txt").write_text("b\n")
        patch, patched = recovery.read(node, st, 60)
        ops.run_test_step(st, node.run_dir, node, patch)
        log = node.run_dir.test_log.read_text()
        self.assertEqual(st["test_run"]["base_tree"], st["base_tree"], log)
        self.assertEqual(st["test_run"]["tested_tree"], patched, log)
        self.assertEqual(st["test_run"]["exit_code"], 0, log)


class CliTest(unittest.TestCase):
    def setUp(self):
        runs = tempfile.mkdtemp(prefix="tcr", dir="/tmp")
        self.addCleanup(shutil.rmtree, runs, True)
        self.env = {**os.environ, "TC_RUNS_DIR": runs}

    def tc(self, *args):
        return subprocess.run([str(TC_RUN), *args], capture_output=True, text=True, env=self.env, timeout=60)

    def base(self, node, *extra):
        return self.tc("start", "--node", node, "--repo", "/tmp", "--sha", "HEAD", "--task", "t",
                       "--test", "true", "--image", "img:1", *extra)

    def test_aws_is_not_implemented(self):
        proc = self.base("aws")
        self.assertEqual(proc.returncode, 2, proc.stderr)
        self.assertIn("not implemented", proc.stderr)

    def test_live_needs_a_signer_url(self):
        proc = self.base("evo", "--test-image", "test:1", "--model", "live")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("--signer-url", proc.stderr)


if __name__ == "__main__":
    unittest.main()
