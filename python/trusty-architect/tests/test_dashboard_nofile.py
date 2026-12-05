"""#12717 (ar-Ta5): the dashboard server raises its own soft open-file limit at startup.

Why: launchd starts it at a soft limit of 256 and request spikes reach it.
What: pins raise toward the target, the hard-limit cap, an unlimited hard limit, a higher soft limit left alone, and a failing setrlimit swallowed.
`resource` calls are mocked; the test process's real limits are never changed.

Test: scripts/test_dashboard_nofile.py
"""
import importlib.util
import io
import os
import resource
import sys
import unittest
from unittest import mock

HERE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scripts")   # shipped layout: scripts/ beside tests/
sys.path.insert(0, HERE)
spec = importlib.util.spec_from_file_location("dashboard_serve_nofile", os.path.join(HERE, "dashboard-serve.py"))
serve = importlib.util.module_from_spec(spec)
spec.loader.exec_module(serve)

INF = resource.RLIM_INFINITY


def run(limits, set_side_effect=None):
    with mock.patch("resource.getrlimit", return_value=limits), \
            mock.patch("resource.setrlimit", side_effect=set_side_effect) as setr, \
            mock.patch("sys.stderr", new_callable=io.StringIO) as err:
        return serve.raise_nofile_soft_limit(), setr, err.getvalue()


class NofileTest(unittest.TestCase):
    def test_raises_low_soft_to_target(self):
        res, setr, _ = run((256, INF))
        self.assertEqual(res, (256, 8192))
        setr.assert_called_once_with(resource.RLIMIT_NOFILE, (8192, INF))

    def test_never_above_hard_limit(self):
        res, setr, _ = run((256, 1024))
        self.assertEqual(res, (256, 1024))
        setr.assert_called_once_with(resource.RLIMIT_NOFILE, (1024, 1024))

    def test_higher_soft_left_alone(self):
        for soft in (16384, INF):
            res, setr, _ = run((soft, INF))
            self.assertEqual(res, (soft, soft))
            setr.assert_not_called()

    def test_failure_swallowed_and_reported(self):
        res, _, err = run((256, INF), set_side_effect=OSError("denied"))
        self.assertIsNone(res)
        self.assertIn("could not raise the open-file limit: denied", err)


if __name__ == "__main__":
    unittest.main()
