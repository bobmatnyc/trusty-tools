"""The installer reloads the gateway job only once launchd has removed the old one (#14837).

What: runs install-mobile-gateway.py's ``main`` against a fake launchctl, tailscale and
lsof, with every path inside a temporary folder. The fake models the launchd behaviour
seen on the host: bootout returns while the job is still being removed, and a
bootstrap in that window fails with status 5 (EIO).
Run: ``python3 -B -m unittest -v test_install_reload`` from this directory.
"""

import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock
import urllib.error

HERE = Path(__file__).resolve().parent
NOT_FOUND = 113


def installer():
    spec = importlib.util.spec_from_file_location("install_mobile_gateway", HERE / "install-mobile-gateway.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Clock:
    """Stands in for the `time` module: sleep advances monotonic, nothing waits."""

    def __init__(self):
        self.now = 0.0

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds


class Launchd:
    """A fake launchctl/tailscale/lsof; `calls` records every launchctl verb in order."""

    def __init__(self, loaded=True, removal_polls=0, print_error=None, bootstrap_error=None):
        self.state = "loaded" if loaded else "gone"
        self.removal_polls = removal_polls  # prints that still find the job after bootout; None: forever
        self.print_error = print_error
        self.bootstrap_error = bootstrap_error
        self.calls = []

    def launchctl(self, verb):
        self.calls.append(verb)
        if verb == "print":
            if self.state == "removing":
                if self.print_error is not None:
                    return self.print_error, "", "Could not print: unexpected error"
                if self.removal_polls is not None and self.removal_polls <= 0:
                    self.state = "gone"
                else:
                    if self.removal_polls is not None:
                        self.removal_polls -= 1
                    return 0, "state = exiting\n", ""
            if self.state == "gone":
                return NOT_FOUND, "", "Could not find service in domain"
            return 0, "state = running\n\tpid = 4242\n", ""
        if verb == "bootout":
            self.state = "removing"
            return 0, "", ""
        if verb == "bootstrap":
            if self.bootstrap_error is not None:
                return 5, "", self.bootstrap_error
            if self.state != "gone":
                return 5, "", "Bootstrap failed: 5: Input/output error\n"
            self.state = "loaded"
            return 0, "", ""
        raise AssertionError(f"unexpected launchctl {verb}")

    def answer(self, args):
        args = [str(arg) for arg in args]
        if args[0] == "launchctl":
            return self.launchctl(args[1])
        if args[:2] == ["tailscale", "status"]:
            return 0, json.dumps({"Self": {"DNSName": "host.example.invalid."}}), ""
        if args[:3] == ["tailscale", "serve", "status"]:
            return 0, "{}", ""
        if args[0] in ("tailscale", "/usr/sbin/lsof") or "--help" in args:
            return 0, "", ""
        raise AssertionError(f"unexpected command {args}")

    def run(self, args, **_):
        code, out, err = self.answer(args)
        return subprocess.CompletedProcess(args, code, out, err)

    def check_output(self, args, **_):
        code, out, err = self.answer(args)
        if code:
            raise subprocess.CalledProcessError(code, args, out, err)
        return out


class Reload(unittest.TestCase):
    def install(self, launchd):
        """Run main() against `launchd`; return the clock it used."""
        module = installer()
        temp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, temp)
        root = temp / "app"
        for name in (*(f"NativeSession/{name}" for name in module.MODULES), "iPhone/Tools/approve.swift",
                     "Trusty Assistants.app/Contents/Resources/enrollment.json"):
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_text("")
        clock = Clock()
        refused = urllib.error.HTTPError(module.PROXY, 401, "Unauthorized", {}, io.BytesIO())
        self.addCleanup(refused.close)
        umask = os.umask(0o022)
        os.umask(umask)
        self.addCleanup(os.umask, umask)
        with mock.patch.multiple(module, ROOT=root, STATE=temp / "state", RUNTIME=temp / "state/runtime",
                                 AGENT=temp / "LaunchAgents/agent.plist", time=clock), \
                mock.patch.object(module.subprocess, "run", launchd.run), \
                mock.patch.object(module.subprocess, "check_output", launchd.check_output), \
                mock.patch.object(module.urllib.request, "urlopen", side_effect=refused), \
                contextlib.redirect_stdout(io.StringIO()):
            module.main()
        return module, clock

    def test_bootstrap_waits_until_print_reports_the_job_gone(self):
        launchd = Launchd(removal_polls=3)
        self.install(launchd)
        first = launchd.calls.index("bootstrap")
        self.assertEqual(launchd.calls[:first], ["print", "bootout", "print", "print", "print", "print"])

    def test_a_job_still_loaded_after_the_bound_stops_without_bootstrap(self):
        launchd = Launchd(removal_polls=None)
        with self.assertRaises(SystemExit) as stop:
            self.install(launchd)
        self.assertNotIn(stop.exception.code, (0, None))
        self.assertIn("mobile-gateway", str(stop.exception.code))
        self.assertIn("still loaded", str(stop.exception.code))
        self.assertNotIn("bootstrap", launchd.calls)
        self.assertGreater(launchd.calls.count("print"), 40)

    def test_another_print_failure_stops_without_bootstrap(self):
        launchd = Launchd(removal_polls=1, print_error=3)
        with self.assertRaises(SystemExit) as stop:
            self.install(launchd)
        self.assertIn("status 3", str(stop.exception.code))
        self.assertNotIn("bootstrap", launchd.calls)

    def test_a_job_not_loaded_is_not_waited_on(self):
        launchd = Launchd(loaded=False)
        self.install(launchd)
        first = launchd.calls.index("bootstrap")
        self.assertEqual(launchd.calls[:first], ["print"])

    def test_a_failed_bootstrap_exits_with_the_launchctl_stderr_tail(self):
        launchd = Launchd(removal_polls=0, bootstrap_error="Bootstrap failed: 5: Input/output error\n")
        with self.assertRaises(SystemExit) as stop:
            self.install(launchd)
        self.assertNotIn(stop.exception.code, (0, None))
        self.assertIn("Bootstrap failed: 5: Input/output error", str(stop.exception.code))
        self.assertEqual(launchd.calls.count("bootstrap"), 1)


if __name__ == "__main__":
    unittest.main()
