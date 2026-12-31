"""Tests for ta-release-to-host.py, with the host faked by a runner over a temp dir.

What: FakeRunner answers the script's fixed command set (test, mkdir, mv, rm, id,
  codesign, launchctl, cat, a binary's --version and health) against a temp-dir
  "host", and `pipe` copies the artifact as ditto would. Fixture binaries are text
  files of key=value lines: version, sign (devid, adhoc or none) and health (ok, bad).
  Nothing here runs ssh, ditto, codesign or launchctl.
Run: python3 -I -m unittest discover -s scripts -p 'test_ta_release_to_host.py'
"""

import importlib.util
import json
import os
import re
import shutil
import signal
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "ta-release-to-host.py")
SPEC = importlib.util.spec_from_file_location("ta_release_to_host", SCRIPT)
mod = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(mod)

STAMP = "20261229T000000Z"


def fields(path):
    try:
        with open(path, encoding="utf-8") as fh:
            return dict(line.split("=", 1) for line in fh.read().split() if "=" in line)
    except OSError:
        return {}


def write(path, **kv):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write("\n".join("%s=%s" % item for item in sorted(kv.items())) + "\n")


MV_WRAPPER = """#!/bin/sh
/bin/mv "$@"
rc=$?
n=$(( $(cat "$MV_COUNT") + 1 )); echo "$n" > "$MV_COUNT"
if [ "$n" = "${KILL_AT:-}" ]; then kill -"$KILL_SIG" "$PPID"; fi
exit $rc
"""
MV_FAILING = """#!/bin/sh
n=$(( $(cat "$MV_COUNT") + 1 ))
if [ "$n" = "${FAIL_AT:-}" ]; then echo "$n" > "$MV_COUNT"; exit 1; fi
"""


class FakeRunner:
    """The host side, played over a temp dir; records every call.

    Move scripts run in a real /bin/sh, given the exact string ssh would send, so the
    quoting and the trap are the ones the host would run. `mv_hooks` puts an mv first
    on PATH that can signal its shell (KILL_AT, KILL_SIG) or fail (FAIL_AT) at the Nth mv.
    """

    def __init__(self, home, tmp):
        self.home, self.tmp, self.calls, self.kicks = home, tmp, [], []
        self.role_json = None  # what `<ta> plan role --json` prints; None: the verb fails
        self.unloaded = set()  # labels booted out and not yet bootstrapped
        self.mv_hooks = None  # {"KILL_AT": "2", "KILL_SIG": "TERM"} or {"FAIL_AT": "5"}
        self.moves_rc = {}  # nth moves script -> (run it?, rc to answer)
        self.moves_seen = 0
        self.probe_rc = 0
        self.signal_after_moves = None  # a signal this process sends itself after a move script
        self.stopped = 0

    def stop(self):
        self.stopped += 1

    def launchctl(self, a, R):
        if a[1] == "kickstart":
            self.kicks.append(a[3])
            return R(0)
        if a[1] == "bootout":
            self.kicks.append("bootout " + a[2])
            self.unloaded.add(a[2])
            return R(0)
        if a[1] == "bootstrap":
            self.kicks.append("bootstrap %s %s" % (a[2], a[3]))
            label = os.path.basename(a[3])[:-len(".plist")]
            self.unloaded.discard("%s/%s" % (a[2], label))
            return R(0)
        if a[2] in self.unloaded:
            return R(113, "", "Could not find service")
        return R(0, "gui/501/x = {\n\tstate = running\n}\n")

    def _path(self, p):
        return p if os.path.isabs(p) else os.path.join(self.home, p)

    def probe(self, paths):
        if self.probe_rc:
            return mod.Result(self.probe_rc, "", "ssh: connection closed")
        return mod.Result(0, "".join("%d\n" % os.lstat(p).st_ino if os.path.lexists(p) else "-\n"
                                     for p in paths))

    def moves(self, argv):
        self.moves_seen += 1
        run, rc = self.moves_rc.get(self.moves_seen, (True, None))
        res = mod.Result(rc, "", "ssh: connection lost")
        if run:
            env = {"PATH": "/bin:/usr/bin", "MV_COUNT": os.path.join(self.tmp, "mv-count")}
            if self.mv_hooks:
                wrap = os.path.join(self.tmp, "mvbin")
                os.makedirs(wrap, exist_ok=True)
                body = MV_WRAPPER if "KILL_AT" in self.mv_hooks else MV_FAILING + MV_WRAPPER[10:]
                with open(os.path.join(wrap, "mv"), "w") as fh:
                    fh.write(body)
                os.chmod(os.path.join(wrap, "mv"), 0o755)
                if not os.path.exists(env["MV_COUNT"]):
                    with open(env["MV_COUNT"], "w") as fh:
                        fh.write("0\n")
                env.update(self.mv_hooks, PATH=wrap + ":/bin:/usr/bin")
            done = subprocess.run(["/bin/sh", "-c", mod.remote_command(argv)], env=env,
                                  capture_output=True, text=True, timeout=30)
            res = mod.Result(done.returncode if rc is None else rc, done.stdout, done.stderr)
        if self.signal_after_moves:
            sig, self.signal_after_moves = self.signal_after_moves, None
            os.kill(os.getpid(), sig)
        return res

    def run(self, argv, host=None, timeout=120):
        self.calls.append(("run", host, list(argv)))
        a, R = argv, mod.Result
        if a[:3] == ["sh", "-c", mod.PROBE]:
            return self.probe(a[4:])
        if a[:2] == ["sh", "-c"]:
            return self.moves(a)
        if a[:2] == ["test", "-f"]:
            return R(0 if os.path.isfile(self._path(a[2])) else 1)
        if a[:2] == ["mkdir", "-p"]:
            for path in a[2:]:
                os.makedirs(path, exist_ok=True)
            return R(0)
        if a[:2] == ["mv", "--"]:  # as real mv: into an existing folder
            dst = os.path.join(a[3], os.path.basename(a[2])) if os.path.isdir(a[3]) else a[3]
            os.rename(a[2], dst)
            return R(0)
        if a[:3] == ["rm", "-rf", "--"]:
            shutil.rmtree(a[3], ignore_errors=True)
            return R(0)
        if a == ["id", "-u"]:
            return R(0, "501\n")
        if a[0] == "codesign":
            sign = fields(a[-1]).get("sign")
            if a[1] == "--verify":
                return R(0 if sign in ("devid", "adhoc") else 1)
            auth = "Developer ID Application: Example (TEAM123)" if sign == "devid" else "Apple Development: x"
            return R(0, "", "Executable=%s\nAuthority=%s\n" % (a[-1], auth))
        if a[0] == "launchctl":
            return self.launchctl(a, R)
        if a[:2] == ["cat", "--"]:
            try:
                with open(self._path(a[2]), encoding="utf-8") as fh:
                    return R(0, fh.read())
            except OSError:
                return R(1, "", "cat: no such file")
        if a[1:] == ["plan", "role", "--json"]:
            return R(0, self.role_json) if self.role_json is not None else R(2, "", "unknown verb")
        if os.path.isfile(a[0]) and a[1:] == ["--version"]:
            return R(0, "ta %s\n" % fields(a[0]).get("version"))
        if os.path.isfile(a[0]) and a[1:] == ["health"]:
            return R(0 if fields(a[0]).get("health", "ok") == "ok" else 1)
        return R(127, "", "fake: unknown command")

    def pipe(self, local_argv, host, remote_argv, timeout=1800):
        self.calls.append(("pipe", host, list(local_argv), list(remote_argv)))
        src, dest = local_argv[-2], remote_argv[-1]
        target = os.path.join(dest, os.path.basename(src))
        if os.path.isdir(src):
            shutil.copytree(src, target)
        else:
            shutil.copy2(src, target)
        return mod.Result(0)


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.home = os.path.join(self.tmp, "host-home")
        self.bin = os.path.join(self.tmp, "host o'pt; x", "bin")  # a space, a quote and a ;
        self.build = os.path.join(self.tmp, "build")
        self.install = os.path.join(self.bin, "ta")
        self.prev = os.path.join(self.bin, "previous", "ta")
        self.log = os.path.join(self.tmp, "release.jsonl")
        self.role_path = os.path.join(self.home, mod.DEFAULT_ROLE_FILE)
        self.set_role("prod\n")
        write(self.install, version="1.0.0", sign="devid")
        write(self.prev, version="0.9.0", sign="devid")
        write(os.path.join(self.build, "ta"), version="2.0.0", sign="devid")
        self.manifest = os.path.join(self.tmp, "manifest.json")
        self.set_manifest()
        self.runner = FakeRunner(self.home, self.tmp)
        self.output = []

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def fresh(self):
        """A new fixture inside one test, for a table of cases."""
        self.tearDown()
        self.setUp()

    def set_role(self, text):
        os.makedirs(os.path.dirname(self.role_path), exist_ok=True)
        with open(self.role_path, "w", encoding="utf-8") as fh:
            fh.write(text)

    def set_manifest(self, top=None, **over):
        art = {"name": "ta", "local": os.path.join(self.build, "ta"), "install": self.install,
               "version": "2.0.0", "health": [self.install, "health"]}
        art.update(over)
        with open(self.manifest, "w", encoding="utf-8") as fh:
            json.dump(dict({"artifacts": [art]}, **(top or {})), fh)

    def main(self, *extra, mode="release", yes=True, labels=("com.example.ta",)):
        argv = [mode, "--host", "prod-mac", "--manifest", self.manifest, "--log", self.log]
        argv += [x for label in labels for x in ("--label", label)]
        argv += (["--yes"] if yes else []) + list(extra)
        return mod.main(argv, runner=self.runner, stamp=STAMP, sleep=lambda _s: None,
                        out=self.output.append)

    def version_at(self, path):
        return fields(path).get("version")

    def pipes(self):
        return [c for c in self.runner.calls if c[0] == "pipe"]

    def assert_host_unchanged(self):
        self.assertEqual(self.version_at(self.install), "1.0.0")
        self.assertEqual(self.version_at(self.prev), "0.9.0")
        self.assertEqual(sorted(os.listdir(self.bin)), ["previous", "ta"])

    def test_plan_mode_touches_nothing(self):
        rc = self.main(mode="plan", yes=False)
        self.assertEqual(rc, 0)
        self.assertEqual(self.runner.calls, [])
        self.assertFalse(os.path.exists(self.log))
        self.assert_host_unchanged()
        self.assertTrue(any("kickstart" in line for line in self.output))

    def test_release_without_yes_is_refused(self):
        rc = self.main(yes=False)
        self.assertEqual(rc, 2)
        self.assertEqual(self.runner.calls, [])
        self.assert_host_unchanged()

    def test_unsigned_or_wrong_authority_stops_before_any_copy(self):
        for sign in ("none", "adhoc"):
            with self.subTest(sign=sign):
                self.runner.calls = []
                write(os.path.join(self.build, "ta"), version="2.0.0", sign=sign)
                rc = self.main()
                self.assertEqual(rc, 1)
                self.assertEqual(self.pipes(), [])
                self.assertEqual([c for c in self.runner.calls if c[1] is not None], [])
                self.assert_host_unchanged()

    def test_missing_role_file_on_the_host_stops(self):
        os.remove(self.role_path)
        rc = self.main()
        self.assertEqual(rc, 1)
        self.assertEqual(self.pipes(), [])
        self.assertFalse(any(c[2][:2] == ["mkdir", "-p"] for c in self.runner.calls if c[0] == "run"))
        self.assertIn("role", self.output[-1])
        self.assert_host_unchanged()

    def test_role_file_accepts_only_prod_or_dev_after_a_trim(self):
        cases = {"": 1, "  \n": 1, "staging\n": 1, "Prod\n": 1, "prod dev\n": 1,
                 "dev\n": 0, "  prod  \n": 0}
        for text, want in cases.items():
            with self.subTest(text=text):
                self.fresh()
                self.set_role(text)
                rc = self.main()
                self.assertEqual(rc, want, self.output)
                if want:
                    self.assertEqual(self.pipes(), [])
                    self.assertIn("step role", self.output[-1])
                    self.assert_host_unchanged()

    def test_ta_plan_role_json_decides_when_the_verb_answers(self):
        cases = {'{"role": "unset", "fires": false, "path": "/x/plan-host-role"}': 1,
                 '{"role": "unknown", "fires": false, "path": "/x/plan-host-role"}': 1,
                 '{"role": "dev", "fires": false, "path": "/x/plan-host-role"}': 0}
        for view, want in cases.items():
            with self.subTest(view=view):
                self.fresh()
                self.set_manifest(top={"role": {"ta": self.install}})
                self.runner.role_json = view
                rc = self.main()
                self.assertEqual(rc, want, self.output)
                self.assertFalse(any(c[2][:1] == ["cat"] for c in self.runner.calls if c[0] == "run"))
        self.fresh()
        self.set_manifest(top={"role": {"ta": self.install}})
        os.remove(self.role_path)
        self.assertEqual(self.main(), 1, "no verb and no role file must refuse")
        self.assertTrue(any(c[2][:1] == ["cat"] for c in self.runner.calls if c[0] == "run"))

    def test_role_file_follows_the_data_dir_override(self):
        base = os.path.join(self.tmp, "override")
        os.makedirs(os.path.join(base, "trusty-agents"))
        with open(os.path.join(base, "trusty-agents", "plan-host-role"), "w") as fh:
            fh.write("prod\n")
        os.remove(self.role_path)
        self.set_manifest(top={"role": {"data_dir": base}})
        self.assertEqual(self.main(), 0, self.output)

    def test_bootstrap_label_boots_out_then_bootstraps_its_plist(self):
        plist = os.path.join(self.home, "Library", "LaunchAgents", "com.example.ta.plist")
        self.set_manifest(top={"labels": {"com.example.ta": {"restart": "bootstrap", "plist": plist}}})
        rc = self.main()
        self.assertEqual(rc, 0, self.output)
        self.assertEqual(self.runner.kicks, ["bootout gui/501/com.example.ta",
                                             "bootstrap gui/501 %s" % plist])
        self.set_manifest(top={"labels": {"com.example.ta": {"restart": "bootstrap"}}})
        self.runner.calls = []
        self.assertEqual(self.main(), 2)
        self.assertEqual(self.runner.calls, [])

    def test_version_mismatch_on_the_host_keeps_the_previous_build(self):
        self.set_manifest(version="2.0.1")
        rc = self.main()
        self.assertEqual(rc, 1)
        self.assertEqual(len(self.pipes()), 1)
        self.assertIn("host-version", self.output[-1])
        self.assertEqual(self.runner.kicks, [])
        self.assert_host_unchanged()

    def test_failed_health_check_restores_and_exits_nonzero(self):
        write(os.path.join(self.build, "ta"), version="2.0.0", sign="devid", health="bad")
        rc = self.main()
        self.assertEqual(rc, 1)
        self.assertIn("step health", self.output[-1])
        self.assertIn("restored and restarted", self.output[-1])
        self.assertEqual(self.runner.kicks, ["gui/501/com.example.ta"] * 2)
        self.assert_host_unchanged()
        with open(self.log, encoding="utf-8") as fh:
            lines = [json.loads(line) for line in fh]
        self.assertTrue(any(r["step"] == "restore" for r in lines))
        self.assertFalse(any("health=bad" in json.dumps(r) for r in lines))

    def launchctl_calls(self):
        return [c for c in self.runner.calls if c[0] == "run" and c[2][:1] == ["launchctl"]]

    def test_no_restart_installs_with_zero_labels_and_no_launchctl(self):
        rc = self.main("--no-restart", labels=())
        self.assertEqual(rc, 0, self.output)
        self.assertEqual(self.version_at(self.install), "2.0.0")
        self.assertEqual(self.version_at(self.prev), "1.0.0")
        self.assertEqual(self.launchctl_calls(), [])
        self.assertTrue(any(c[2] == [self.install, "health"] for c in self.runner.calls if c[0] == "run"))

    def test_no_restart_with_a_label_is_refused(self):
        rc = self.main("--no-restart")
        self.assertEqual(rc, 2)
        self.assertIn("--no-restart", self.output[-1])
        self.assertEqual(self.runner.calls, [])
        self.assert_host_unchanged()

    def test_no_restart_failing_health_argv_fails_the_run(self):
        write(os.path.join(self.build, "ta"), version="2.0.0", sign="devid", health="bad")
        rc = self.main("--no-restart", labels=())
        self.assertEqual(rc, 1, self.output)
        self.assertIn("step health", self.output[-1])
        self.assertEqual(self.launchctl_calls(), [])
        self.assert_host_unchanged()

    def test_release_swaps_in_and_keeps_one_previous(self):
        rc = self.main()
        self.assertEqual(rc, 0, self.output)
        self.assertEqual(self.version_at(self.install), "2.0.0")
        self.assertEqual(self.version_at(self.prev), "1.0.0")
        self.assertEqual(sorted(os.listdir(self.bin)), ["previous", "ta"])
        self.assertEqual(os.listdir(os.path.dirname(self.prev)), ["ta"])

    def test_rollback_swaps_previous(self):
        rc = self.main(mode="rollback")
        self.assertEqual(rc, 0, self.output)
        self.assertEqual(self.version_at(self.install), "0.9.0")
        self.assertEqual(self.version_at(self.prev), "1.0.0")
        self.assertEqual(self.pipes(), [])
        self.assertEqual(self.runner.kicks, ["gui/501/com.example.ta"])
        self.assertEqual(sorted(os.listdir(self.bin)), ["previous", "ta"])

    def test_never_copy_path_is_refused(self):
        aws = os.path.join(self.tmp, "home", ".aws", "credentials")
        write(aws, k="v")
        folder = os.path.join(self.build, "chat")
        write(os.path.join(folder, ".env.local"), k="v")
        sha = {"git_sha": "a" * 40, "version": None}
        link = os.path.join(self.build, "ta-link")  # #14729: a symlink into a fake ~/.aws
        os.symlink(aws, link)
        linked = os.path.join(self.build, "linked")
        write(os.path.join(linked, "SOURCE_SHA"), k="v")
        os.symlink(aws, os.path.join(linked, "creds"))
        outside = os.path.join(self.build, "outside")
        write(os.path.join(outside, "SOURCE_SHA"), k="v")
        os.symlink(os.path.join(self.tmp, "elsewhere"), os.path.join(outside, "out"))
        upper = os.path.join(self.tmp, "home", ".AWS", "ta")
        write(upper, k="v")
        mixed = os.path.join(self.build, "mixed")
        write(os.path.join(mixed, ".Env"), k="v")
        cases = {"aws": {"local": aws},
                 "env inside a folder": dict(sha, local=folder),
                 "install path": {"install": os.path.join(self.bin, "owner-token")},
                 "symlinked local path": {"local": link},
                 "symlink inside a folder into .aws": dict(sha, local=linked),
                 "symlink inside a folder to outside it": dict(sha, local=outside),
                 "case: .AWS": {"local": upper},
                 "case: .Env inside a folder": dict(sha, local=mixed)}
        for name, over in cases.items():
            with self.subTest(case=name):
                self.runner.calls = []
                self.set_manifest(**over)
                rc = self.main()
                self.assertEqual(rc, 2)
                self.assertEqual([c for c in self.runner.calls if c[1] is not None], [])
                self.assertIn("never-copy", self.output[-1])
                self.assert_host_unchanged()

    def moves_calls(self):
        return [c for c in self.runner.calls if c[0] == "run" and c[2][:2] == ["sh", "-c"]
                and c[2][2] != mod.PROBE]

    def test_a_signal_mid_swap_leaves_the_old_or_the_new_install(self):
        for sig in ("TERM", "HUP", "INT"):
            for kill_at in ("1", "2", "3"):
                with self.subTest(sig=sig, kill_at=kill_at):
                    self.fresh()
                    self.runner.mv_hooks = {"KILL_AT": kill_at, "KILL_SIG": sig}
                    rc = self.main()
                    self.assertTrue(os.path.isfile(self.install), "nothing at the install path")
                    self.assertIn(self.version_at(self.install), ("1.0.0", "2.0.0"))
                    self.assertEqual(rc, 1, self.output)
                    self.assertIn("nothing was swapped", self.output[-1])
                    self.assert_host_unchanged()
                    with open(self.log, encoding="utf-8") as fh:
                        swaps = [json.loads(line) for line in fh if '"step": "swap"' in line]
                    self.assertEqual([r["rc"] for r in swaps], [70], "the host script was signalled")

    def test_a_local_signal_waits_for_the_swap_and_then_restores(self):
        self.runner.signal_after_moves = signal.SIGHUP
        rc = self.main()
        self.assertEqual(rc, 1, self.output)
        self.assertIn("step signal", self.output[-1])
        self.assertIn("restored and restarted", self.output[-1])
        self.assert_host_unchanged()

    def test_a_move_that_completes_but_returns_255_is_probed(self):
        bad = {"version": "2.0.0", "sign": "devid", "health": "bad"}
        cases = [("swap ran, rc 255", {}, {1: (True, 255)}, 0, "2.0.0", "1.0.0", "done"),
                 ("swap did not run, rc 255", {}, {1: (False, 255)}, 1, "1.0.0", "0.9.0", "nothing was swapped"),
                 ("restore ran, rc 255", bad, {2: (True, 255)}, 1, "1.0.0", "0.9.0", "restored and restarted"),
                 ("restore did not run, rc 255", bad, {2: (False, 255)}, 3, "2.0.0", "1.0.0", "step restore")]
        for name, build, moves_rc, want_rc, at_install, at_prev, said in cases:
            with self.subTest(case=name):
                self.fresh()
                if build:
                    write(os.path.join(self.build, "ta"), **build)
                self.runner.moves_rc = moves_rc
                rc = self.main()
                self.assertEqual(rc, want_rc, self.output)
                self.assertEqual(self.version_at(self.install), at_install)
                self.assertEqual(self.version_at(self.prev), at_prev)
                self.assertIn(said, self.output[-1])

    def test_a_probe_error_is_not_read_as_absent(self):
        self.runner.probe_rc = 255
        rc = self.main()
        self.assertEqual(rc, 1, self.output)
        self.assertIn("probe", self.output[-1])
        self.assertEqual(self.moves_calls(), [])
        self.assert_host_unchanged()

    def test_a_failed_restore_stops_and_leaves_the_host_as_found(self):
        write(os.path.join(self.build, "ta"), version="2.0.0", sign="devid", health="bad")
        self.runner.mv_hooks = {"FAIL_AT": "5"}  # swap is moves 1-3; restore's 2nd move fails
        rc = self.main()
        self.assertEqual(rc, 3, self.output)
        self.assertIn("step restore", self.output[-1])
        self.assertEqual(self.version_at(self.install), "2.0.0")
        self.assertEqual(self.version_at(self.prev), "1.0.0")
        self.assertEqual(self.runner.kicks, ["gui/501/com.example.ta"])

    def test_rollback_refuses_with_no_previous(self):
        os.remove(self.prev)
        rc = self.main(mode="rollback")
        self.assertEqual(rc, 1, self.output)
        self.assertIn("rollback-check", self.output[-1])
        self.assertEqual(self.moves_calls(), [])
        self.assertEqual(self.version_at(self.install), "1.0.0")
        self.assertEqual(self.runner.kicks, [])


class StopTests(unittest.TestCase):
    def test_moves_script_refuses_an_existing_destination_folder(self):
        tmp = tempfile.mkdtemp()
        try:
            a, b, c, d = (os.path.join(tmp, n) for n in ("a", "b", "c", "d dir"))
            for path in (a, c):
                write(path, k="v")
            os.mkdir(d)  # real mv would move c INTO d; the script must refuse and undo a -> b
            done = subprocess.run(["/bin/sh", "-c", mod.moves_script([(a, b), (c, d)])],
                                  capture_output=True, text=True, timeout=10)
            self.assertEqual(done.returncode, 72, done.stderr)
            self.assertEqual(sorted(os.listdir(tmp)), ["a", "c", "d dir"])
            self.assertEqual(os.listdir(d), [])
        finally:
            shutil.rmtree(tmp)

    def test_run_quotes_a_path_with_a_space_a_quote_and_a_semicolon(self):
        weird = "/x/a b/it's; echo INJECTED $(echo SUB) `echo BT`"
        seen = []

        class Proc:
            returncode = 0

            def communicate(self, timeout=None):
                return "", ""

        runner = mod.Runner()
        runner._spawn = lambda argv, **kw: seen.append(argv) or Proc()
        runner.run(["printf", "%s\n", weird], host="prod-mac")
        self.assertEqual(seen[0][:5], ["ssh", "-o", "BatchMode=yes", "--", "prod-mac"])
        shell = subprocess.run(["/bin/sh", "-c", seen[0][5]], capture_output=True, text=True, timeout=10)
        self.assertEqual(shell.stdout, weird + "\n")

    def test_stop_signals_only_recorded_live_children(self):
        class Proc:
            def __init__(self, alive):
                self.alive, self.terms = alive, 0

            def poll(self):
                return None if self.alive else 0

            def terminate(self):
                self.terms += 1

        runner = mod.Runner()
        runner.started = [Proc(True), Proc(False)]
        runner.stop()
        self.assertEqual([p.terms for p in runner.started], [1, 0])
        with open(SCRIPT, encoding="utf-8") as fh:
            source = fh.read()
        self.assertIsNone(re.search(r"\b(pkill|killall)\b|os\.kill(pg)?\(", source))


if __name__ == "__main__":
    unittest.main()
