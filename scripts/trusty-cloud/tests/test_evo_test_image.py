"""On the remote node the test step runs only in a `--test-image` container (#14140).

Why: over plain ssh the test's processes and folder outlived `tc-run stop`, and no listing by label showed them.
What: `start` and `finalize` through `cli.main` with process creation recorded; no ssh, docker or agent runs.
Test: this file.
"""
# #14140: no test on the node outside a labelled container.

import contextlib
import io
import json
import os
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

from tc_run import cli, metrics, nodes  # noqa: E402
from tc_run.rundir import RunDir  # noqa: E402
from pinned import pin_known_hosts  # noqa: E402

RUN_ID = "r20261226-080000-abcd"


def setUpModule():
    unittest.addModuleCleanup(pin_known_hosts())


class EvoTestImageTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="tci", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.runs = self.tmp / "runs"
        env = mock.patch.dict(os.environ, {"TC_RUNS_DIR": str(self.runs)})
        env.start()
        self.addCleanup(env.stop)
        self.signer_log = self.tmp / "signer.jsonl"
        self.signer_log.write_text(json.dumps({"event": "start", "port": 8711, "upstream_fake": True}) + "\n")

    def verb(self, argv, refuse):
        """`tc-run <argv>` in this process: (exit code, stdout, stderr, the refused argvs); no refused one starts."""
        seen, real = [], subprocess.Popen

        def popen(args, *more, **kw):
            if not refuse(args):
                return real(args, *more, **kw)
            seen.append(list(args))
            raise OSError("no such process may start in this test")

        out, err = io.StringIO(), io.StringIO()
        with mock.patch.object(subprocess, "Popen", popen), contextlib.redirect_stdout(out), \
                contextlib.redirect_stderr(err):
            code = cli.main(argv)
        return code, out.getvalue(), err.getvalue(), seen

    def start_argv(self, node, *extra):
        return ["start", "--node", node, "--image", "img:1", "--repo", "/tmp", "--sha", "HEAD", "--task", "t",
                "--test", "true", *extra]

    def test_start_on_evo_without_a_test_image_is_refused_before_any_process_or_run(self):
        link = ["--model", "fake-upstream", "--signer-url", "http://127.0.0.1:8711", "--fwd-image", "fwd:1",
                "--signer-log", str(self.signer_log)]
        for model in ([], link):
            for image in ([], ["--test-image", ""], ["--test-image", " "]):
                with self.subTest(model=model[1:2], image=image):
                    shutil.rmtree(self.runs, True)
                    code, out, err, seen = self.verb(self.start_argv("evo", *model, *image), lambda args: True)
                    self.assertEqual(seen, [], "no ssh, agent or other process was started")
                    self.assertEqual((code, out), (1, ""), err)
                    self.assertRegex(err, r"(?m)^tc-run: --node evo needs --test-image")
                    self.assertEqual(list(self.runs.glob("*")), [], "no run is left behind")

    def test_start_on_the_local_node_needs_no_test_image(self):
        state = cli.new_state(cli._parser().parse_args(self.start_argv("local")), RUN_ID)
        self.assertIsNone(state["test_image"])
        self.assertEqual(nodes.make_node(state, RunDir(self.tmp)).test_argv(), (["sh", "-c", nodes.TEST_SCRIPT], {}))

    def saved_run(self, image, stopped):
        """A run of an older tc-run, as its run.json says: an ended task, no agent, `image` as its test image."""
        state = cli.new_state(cli._parser().parse_args(self.start_argv("evo", "--test-image", "test:1")), RUN_ID)
        state.update(test_image=image, source_dir=str(HERE), session_id="s1", tasks=[{"status": "done", "started": state["times"]["started"]}])
        rd = RunDir.for_id(RUN_ID)
        shutil.rmtree(rd.path, True)
        rd.create()
        if stopped:
            state["stop"] = {"by": "operator", "reason": "test", "at": state["times"]["started"], "patch_saved": True}
            rd.patch.write_bytes(b"")
        rd.save(state)
        return rd

    def test_finalize_of_a_saved_evo_run_without_a_test_image_fails_and_records_no_result(self):
        for image in (None, "", " "):
            for stopped in (True, False):
                with self.subTest(image=image, stopped=stopped):
                    rd = self.saved_run(image, stopped)
                    code, out, err, seen = self.verb(["finalize", RUN_ID], lambda args: args[0] == "ssh")
                    self.assertEqual(seen, [], "no ssh was started")
                    self.assertEqual((code, out), (1, ""), err)
                    self.assertRegex(err, r"(?m)^tc-run: .*--test-image")
                    state = rd.load()
                    self.assertEqual((state["test_run"], state["finalized_at"], state.get("cleanup")),
                                     (None, None, None), "neither a test result nor a clean node is recorded")
                    self.assertEqual(metrics.build(state, [], None)["test"]["exit_code"], "unknown")

    def test_the_evo_node_itself_never_runs_the_test_without_an_image(self):
        for image in (None, "", " "):
            with self.subTest(image=image):
                rd = self.saved_run(image, True)
                node = nodes.make_node(rd.load(), rd)
                with mock.patch.object(subprocess, "Popen", side_effect=AssertionError("a process started")), \
                        self.assertRaisesRegex(nodes.NodeError, "--test-image"):
                    node.run_test(b"", "true", 5)


if __name__ == "__main__":
    unittest.main()
