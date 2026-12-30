"""Mock-run guards, offline: the tcode build check and the empty credential chain (#14140).

Why: a Mac mock run found a stale tcode on PATH (0.8.4, no `echo-edit`),
and an unknown mock mode then built a live Bedrock client from the
operator's own credentials. A mock run must refuse such a binary before any
session, and must start tcode with no credential it could reach.
What: `guard.check_build` against this checkout's history (and a temp repo
for a mode newer than the record log); `guard.check_node` on the node with its
node commands stubbed; `cli.main(["start", ...])` refusing before the agent;
the local and remote node serve env of a mock run.
Test: this file.
"""
# #14140: mock-run guard tests.

import functools
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))

from tc_run import cli, guard, nodes  # noqa: E402
from tc_run.rundir import RunDir, now_iso  # noqa: E402
from pinned import pin_known_hosts  # noqa: E402

CREDENTIALS = {
    "AWS_ACCESS_KEY_ID": "AKIAFAKEFORTESTS0001", "AWS_SECRET_ACCESS_KEY": "fake-secret-for-tests",
    "AWS_SESSION_TOKEN": "fake-session-token", "AWS_PROFILE": "operator-profile",
    "AWS_CONTAINER_CREDENTIALS_FULL_URI": "http://127.0.0.1:9/creds", "AWS_WEB_IDENTITY_TOKEN_FILE": "/x/token",
    "OPENROUTER_API_KEY": "sk-or-fake", "ANTHROPIC_API_KEY": "sk-ant-fake", "OPENAI_API_KEY": "sk-fake",
    "FIREWORKS_API_KEY": "fw-fake", "GITHUB_TOKEN": "ghp_fake", "TRUSTY_AWS_REGION": "us-west-2",
    "TCODE_MOCK_LLM": "inherited-mode",
}
EMPTY_CHAIN = {"AWS_EC2_METADATA_DISABLED": "true", "AWS_CONFIG_FILE": "/dev/null",
               "AWS_SHARED_CREDENTIALS_FILE": "/dev/null"}


def setUpModule():
    unittest.addModuleCleanup(pin_known_hosts())


def git(*args, cwd=HERE):
    return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True).stdout.strip()


def version_at(rev, semver="0.8.5"):
    """`tcode --version` of a build at `rev` of this checkout."""
    return f"tcode {semver} ({git('rev-parse', '--short', rev)} {git('log', '-1', '--format=%cd', '--date=short', rev)})"


@functools.lru_cache(maxsize=1)
def stale_rev():
    """The parent of the commit whose tree first defines `TCODE_MOCK_RECORD`: a build before the record log."""
    path, needle = guard.RECORD_MARK
    added = git("log", "--format=%H", "--reverse", f"-S{needle}", "HEAD", "--", f":(top){path}").splitlines()[0]
    return f"{added}^"


def commit_tree(repo, files, message):
    """Write `files` (path -> text) into `repo` and commit them; return the commit sha."""
    for name, text in files.items():
        (repo / name).parent.mkdir(parents=True, exist_ok=True)
        (repo / name).write_text(text)
    git("add", "-A", cwd=repo)
    git("-c", "user.name=t", "-c", "user.email=t@invalid", "-c", "commit.gpgsign=false",
        "commit", "-q", "--allow-empty", "-m", message, cwd=repo)
    return git("rev-parse", "HEAD", cwd=repo)


def state(node, **over):
    st = {"run_id": "r1", "node": node, "image": "trusty-cloud-node:0123456789ab", "model": "mock",
          "mock_mode": "echo-edit", "signer_url": None, "region": "us-east-1", "cpus": "2", "memory": "4g",
          "test": "true", "test_image": None, "deadline_s": 1800, "times": {"started": now_iso()}}
    st.update(over)
    return st


class BuildCheckTest(unittest.TestCase):
    """`guard.check_build`: the build behind `tcode --version` must have the record log and the mode."""

    def test_a_build_of_this_checkout_passes(self):
        line = version_at("HEAD")
        self.assertEqual(guard.check_build(f"{line}\n", "echo-edit"), line)

    def test_a_stale_build_is_refused(self):
        line = version_at(stale_rev(), semver="0.8.4")
        with self.assertRaisesRegex(guard.GuardError, r"stale tcode 0\.8\.4 .*TCODE_MOCK_RECORD"):
            guard.check_build(line, "echo")

    def test_the_build_tree_decides_whatever_the_ancestry(self):
        """#14139: an old tree is refused, a tree with the record log and the mode passes, an unknown sha is
        refused; no commit of this checkout is consulted, so a squash cannot break the check."""
        repo = Path(tempfile.mkdtemp(prefix="tcg", dir="/tmp"))
        self.addCleanup(shutil.rmtree, repo, True)
        git("init", "-q", cwd=repo)
        record_path, record_line = guard.RECORD_MARK
        mode_dir = guard.mode_mark("echo")[0]
        old = commit_tree(repo, {f"{mode_dir}/mock_llm.rs": 'pub const MOCK_LLM_ECHO: &str = "echo";\n'}, "old")
        record = commit_tree(repo, {record_path: record_line + "\n"}, "record")
        mode = commit_tree(repo, {f"{mode_dir}/mock_llm_edit.rs": 'pub const MOCK_LLM_ECHO_EDIT: &str = "echo-edit";\n'},
                           "mode")
        with self.assertRaisesRegex(guard.GuardError, r"stale tcode 0\.8\.4 .*TCODE_MOCK_RECORD"):
            guard.check_build(f"tcode 0.8.4 ({old[:9]} 2026-12-24)", "echo", tree=repo)
        self.assertIn(record[:9], guard.check_build(f"tcode 0.9.0 ({record[:9]} 2026-12-24)", "echo", tree=repo))
        with self.assertRaisesRegex(guard.GuardError, r"lacks mock mode 'echo-edit'"):
            guard.check_build(f"tcode 0.9.0 ({record[:9]} 2026-12-24)", "echo-edit", tree=repo)
        self.assertIn(mode[:9], guard.check_build(f"tcode 0.9.1 ({mode[:9]} 2026-12-24)", "echo-edit", tree=repo))
        with self.assertRaisesRegex(guard.GuardError, r"not in this checkout's history"):
            guard.check_build("tcode 0.9.1 (0000000 2026-12-24)", "echo-edit", tree=repo)

    def test_a_build_this_checkout_does_not_know_is_refused(self):
        with self.assertRaisesRegex(guard.GuardError, r"not in this checkout's history"):
            guard.check_build("tcode 0.8.5 (0000000 2026-12-23)", "echo")

    def test_output_that_is_not_tcode_version_is_refused(self):
        for text in ("Python 3.12.1", "tcode 0.8.5 (unknown unknown)", ""):
            with self.subTest(text=text), self.assertRaisesRegex(guard.GuardError, "cannot tell the build"):
                guard.check_build(text, "echo")

    def test_a_mode_the_driver_does_not_know_is_refused_at_start(self):
        with self.assertRaisesRegex(guard.GuardError, "unknown mock mode 'echo-nope'"):
            guard.check_mode("echo-nope")
        args = cli._parser().parse_args(["start", "--node", "local", "--repo", "/tmp", "--sha", "HEAD", "--task",
                                         "t", "--test", "true", "--mock-mode", "echo-nope"])
        with self.assertRaisesRegex(cli.UsageError, "unknown mock mode 'echo-nope'"):
            cli.new_state(args, "r1")


class EvoProbeTest(unittest.TestCase):
    """On the node the image's tcode answers `--version` in a throwaway container, before any session."""

    def setUp(self):
        runs = tempfile.mkdtemp(prefix="tcr", dir="/tmp")
        self.addCleanup(shutil.rmtree, runs, True)
        env = mock.patch.dict(os.environ, {"TC_RUNS_DIR": runs})
        env.start()
        self.addCleanup(env.stop)
        self.seen = []

    def answer(self, text):
        def run(node, argv, stdin=None, timeout=600, env=None, check=True):
            self.seen.append(argv)
            return subprocess.CompletedProcess(argv, 0, text.encode(), b"")
        return mock.patch.object(nodes.EvoNode, "run", run)

    def test_the_probe_runs_the_images_tcode_with_no_network_and_the_empty_chain(self):
        rd = RunDir(Path(tempfile.mkdtemp(prefix="tcr", dir="/tmp")))
        self.addCleanup(shutil.rmtree, rd.path, True)
        node = nodes.make_node(state("evo"), rd)
        with self.answer(version_at("HEAD") + "\n"):
            self.assertEqual(guard.check_node(node, "echo-edit"), version_at("HEAD"))
        (argv,) = self.seen
        words = shlex.split(argv[-1])
        self.assertEqual(words[:6], ["docker", "--context", "rootless", "run", "--rm", "--name"])
        self.assertEqual(words[-3:], ["trusty-cloud-node:0123456789ab", "tcode", "--version"])
        joined = " ".join(words)
        for flag in ("--label trusty-cloud.run=r1", "--network none", "-e TCODE_MOCK_LLM=echo-edit",
                     *(f"-e {k}={v}" for k, v in EMPTY_CHAIN.items())):
            self.assertIn(flag, joined)

    def test_start_refuses_a_stale_image_before_the_agent_starts(self):
        argv = ["start", "--node", "evo", "--image", "trusty-cloud-node:0123456789ab", "--test-image", "test:1",
                "--repo", "/tmp",
                "--sha", "HEAD", "--task", "t", "--test", "true", "--mock-mode", "echo-edit"]
        stale = version_at(stale_rev(), semver="0.8.4")
        started, real = [], subprocess.Popen

        def spy(args, *rest, **kw):             # git still runs; only the agent start is recorded
            started.append(list(args))
            return real(args, *rest, **kw)

        with self.answer(stale), mock.patch.object(cli.subprocess, "Popen", spy), \
                mock.patch("sys.stdout"), mock.patch("sys.stderr") as err:
            self.assertEqual(cli.main(argv), 1)
        self.assertEqual([a for a in started if "_agent" in a], [], "no agent was started")
        self.assertIn("stale tcode 0.8.4", "".join(c.args[0] for c in err.write.call_args_list))
        self.assertEqual(len(self.seen), 1, "one probe, no session")


class MockEnvTest(unittest.TestCase):
    """A mock run's tcode gets the mode and an empty credential chain, local and on the node."""

    def local(self, **over):
        rd = RunDir(Path(tempfile.mkdtemp(prefix="tcr", dir="/tmp")))
        self.addCleanup(shutil.rmtree, rd.path, True)
        node = nodes.make_node(state("local", **over), rd)
        self.addCleanup(node.remove)
        return node

    def test_local_mock_passes_the_mock_mode_to_tcode(self):
        env = self.local().serve_env()
        self.assertEqual(env["TCODE_MOCK_LLM"], "echo-edit")
        self.assertTrue(env["TCODE_MOCK_RECORD"].endswith("node-mock-requests.jsonl"))

    def test_evo_mock_passes_the_mock_mode_to_tcode(self):
        words = shlex.split(nodes.make_node(state("evo"), RunDir(Path("/nonexistent"))).serve_argv()[-1])
        self.assertIn("TCODE_MOCK_LLM=echo-edit", words)

    def test_local_mock_serve_env_holds_no_credential_and_disables_the_chain(self):
        with mock.patch.dict(os.environ, CREDENTIALS):
            node = self.local()
            env = node.serve_env()
        for name, value in CREDENTIALS.items():
            if name != "TCODE_MOCK_LLM":
                self.assertFalse(name in env, f"{name} passed through")   # never print the env
            self.assertFalse(value in "\n".join(env.values()), f"the value of {name} passed through")
        self.assertEqual({k: env[k] for k in EMPTY_CHAIN}, EMPTY_CHAIN)
        self.assertEqual(sorted(k for k in env if k.startswith("AWS_")), sorted(EMPTY_CHAIN))
        home = Path(env["HOME"])
        self.assertNotEqual(home, Path.home())
        self.assertEqual(list(home.iterdir()), [], "no ~/.env.local, ~/.aws or home .trusty-tools directory to read")
        self.assertEqual(node.serve_cwd(), str(home), "the ~/.env.local walk starts in the empty home")
        node.remove()
        self.assertFalse(home.exists(), "the run's empty home goes with the run")

    def test_evo_mock_serve_env_holds_no_credential_and_disables_the_chain(self):
        words = shlex.split(nodes.make_node(state("evo"), RunDir(Path("/nonexistent"))).serve_argv()[-1])
        flags = [w for prev, w in zip(words, words[1:]) if prev == "-e"]
        self.assertTrue(all("=" in f for f in flags), f"a bare -e NAME copies the remote env: {flags}")
        names = {f.split("=", 1)[0] for f in flags}
        self.assertEqual(names, {"TCODE_MOCK_LLM", "TCODE_MOCK_RECORD", "TCODE_CADENCE_TURNS",
                                 "TC_DEADLINE_S", "TC_KILL_GRACE_S",
                                 *EMPTY_CHAIN})
        for name, value in EMPTY_CHAIN.items():
            self.assertIn(f"{name}={value}", flags)


if __name__ == "__main__":
    unittest.main()
