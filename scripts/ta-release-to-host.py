#!/usr/bin/env python3
"""ta-release-to-host.py: release signed builds from the build Mac to the production host.

Why: production runs on another Mac, where nothing is compiled. Binaries, apps and
  source folders are built and signed here, copied with ditto, checked on the host
  for signature and version, and swapped in with the previous build kept beside them.
What: reads a JSON manifest (scripts/ta-release-manifest.example.json). Modes:
  plan (default) prints every step and runs nothing; release and rollback need --yes.
  release:
    1. local: refuse a never-copy path (NEVER_COPY), check every binary or .app with
       `codesign --verify --strict` and an `Authority=Developer ID Application` line
       of `codesign -dvv`, and a folder's SOURCE_SHA. Any failure stops before a copy.
    2. host: refuse unless the plan role is prod or dev (`<role.ta> plan role --json`,
       else the trimmed text of plan-host-role in the ta data dir), copy each artifact with
       `ditto -c -k | ssh host ditto -x -k` into <install dir>/.release-<ts>/, check
       the host copy's signature and version.
    3. swap, one host `sh -c` per artifact (moves_script), all or nothing with its own
       trap and undo: the current install moves to <install dir>/previous/<name> (the
       older previous waits in the staging dir and is deleted on success, so exactly
       one previous is kept), the staged copy moves into place. After any rc but 0
       (ssh 255 too) the inodes on the host decide: done, undone, or exit 3.
    4. `launchctl kickstart -k gui/<uid>/<label>` per label, or for a manifest label
       with restart "bootstrap": bootout, wait until unloaded, bootstrap its plist
       (release-workflow.md, launchd restart sequence). Then a health check:
       state = running per label, and each artifact's optional `health` command.
     --no-restart installs with no --label and runs no launchctl at all: copy, checks,
       swap and the `health` commands only. It is refused together with --label.
  A failure from the swap on restores every artifact, restarts the labels again and
  exits 1 naming the failed step. rollback swaps previous/ and the install the same
  way, and swaps back on a failed health check. A restore not confirmed by the probe
  stops there, leaves the host as found and exits 3.
  Stop: before the first swap, SIGINT, SIGTERM or SIGHUP signal only the child
  processes this script started (Runner). From the first swap on, a signal waits for
  the step in flight, then counts as a failure: restore and restart.
  Log: one JSON line per step to --log; step, artifact, path, ok and rc, no output.
Exit: 0 done or planned; 1 a check or step failed (host unchanged or restored);
  2 usage or refused input; 3 the restore failed, host state needs a person.
Portability: Python 3.9 stdlib only, safe under `python3 -I`.
Test: scripts/test_ta_release_to_host.py
  (`python3 -I -m unittest discover -s scripts -p 'test_ta_release_to_host.py'`).
"""

import argparse
import json
import os
import re
import signal
import sys
import time

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "lib"))

from ta_release_common import (  # noqa: E402
    DEFAULT_ROLE_FILE, DEV_ID, HEALTH_TRIES, NAME_RE, NEVER_COPY, PROBE, NeedsPerson, Refused,
    Result, Runner, StepFailed, load_manifest, moves_script, remote_command, role_file,
    role_from_json, role_word, utc_stamp, walk_never_copy)

__all__ = ["DEFAULT_ROLE_FILE", "NEVER_COPY", "PROBE", "Result", "Runner", "main",
           "moves_script", "remote_command"]
SIGNALS = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)


class Release:
    """One run against one host. All commands go through the injected runner."""

    def __init__(self, args, manifest, runner, log_path, stamp, sleep=time.sleep, out=print):
        self.host, self.labels = args.host, args.label
        self.no_restart = args.no_restart
        self.arts, self.role = manifest["artifacts"], manifest["role"]
        self.label_opts = manifest.get("labels", {})
        self.runner, self.log_path, self.sleep, self.out = runner, log_path, sleep, out
        self.stamp = stamp
        self.uid = None
        self.swapped = []  # (artifact, restore moves, old inodes, new inodes)
        self.deferring, self.pending = False, None

    # paths on the host
    def dirs(self, art):
        parent, name = os.path.split(art["install"])
        stage = "%s/.release-%s" % (parent, self.stamp)
        return {"name": name, "stage": stage, "staged": stage + "/" + name,
                "prev_dir": parent + "/previous", "prev": parent + "/previous/" + name,
                "older": stage + "/.older-" + name, "failed": stage + "/.failed-" + name}

    def log(self, step, ok, **fields):
        if not self.log_path:
            return
        rec = {"ts": utc_stamp(), "host": self.host, "step": step, "ok": ok}
        rec.update(fields)
        with open(self.log_path, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(rec, sort_keys=True) + "\n")

    def remote(self, step, argv, art=None, check=True, timeout=120):
        res = self.runner.run(argv, host=self.host, timeout=timeout)
        self.log(step, res.rc == 0, rc=res.rc, artifact=art and art["name"])
        if check and res.rc != 0:
            raise StepFailed(step, "%s exited %d on %s" % (argv[0], res.rc, self.host))
        return res

    # checks
    def check_signature(self, step, art, path, host):
        res = self.runner.run(["codesign", "--verify", "--strict", path], host=host)
        if res.rc != 0:
            self.log(step, False, artifact=art["name"], rc=res.rc, check="codesign-verify")
            raise StepFailed(step, "%s: codesign --verify --strict failed for %s" % (art["name"], path))
        res = self.runner.run(["codesign", "-dvv", path], host=host)
        lines = (res.out + "\n" + res.err).splitlines()
        if res.rc != 0 or not any(line.startswith(DEV_ID) for line in lines):
            self.log(step, False, artifact=art["name"], rc=res.rc, check="authority")
            raise StepFailed(step, "%s: %s is not signed by a Developer ID Application" % (art["name"], path))
        self.log(step, True, artifact=art["name"], path=path)

    def local_checks(self):
        for art in self.arts:
            walk_never_copy(art)
            want_dir = art["kind"] != "binary"
            if not (os.path.isdir(art["local"]) if want_dir else os.path.isfile(art["local"])):
                self.log("local-check", False, artifact=art["name"], path=art["local"])
                raise StepFailed("local-check", "%s: %s is not a %s" % (
                    art["name"], art["local"], "folder" if want_dir else "file"))
            if art["kind"] == "folder":
                if read_text(os.path.join(art["local"], "SOURCE_SHA")) != art["git_sha"]:
                    self.log("local-check", False, artifact=art["name"], check="source-sha")
                    raise StepFailed("local-check", "%s: SOURCE_SHA is not %s" % (art["name"], art["git_sha"]))
                self.log("local-check", True, artifact=art["name"])
            else:
                self.check_signature("local-signature", art, art["local"], None)

    def role_check(self):
        """Refuse unless the host's plan role is prod or dev (plan/role.rs)."""
        ta, path = self.role.get("ta"), role_file(self.role)
        if ta:
            res = self.runner.run([ta, "plan", "role", "--json"], host=self.host)
            if res.rc == 0 and isinstance(parse_json(res.out), dict):
                word = role_from_json(res.out)
                self.log("role", word is not None, via="ta plan role", role=word)
                if word is None:
                    raise StepFailed("role", "%s: `ta plan role` reports no prod or dev role; "
                                     "set it by hand first" % self.host)
                return
        res = self.runner.run(["cat", "--", path], host=self.host)
        word = role_word(res.out) if res.rc == 0 else None
        self.log("role", word is not None, via="role file", path=path, role=word)
        if word is None:
            why = "is absent or unreadable" if res.rc != 0 else "holds no prod or dev role (empty or unknown)"
            raise StepFailed("role", "%s: %s %s; write the role by hand first" % (self.host, path, why))

    def host_uid(self):
        res = self.remote("host-uid", ["id", "-u"])
        uid = res.out.strip()
        if not uid.isdigit():
            raise StepFailed("host-uid", "id -u printed no number")
        self.uid = uid

    def check_version(self, art, path):
        if art["kind"] == "folder":
            got = self.remote("host-version", ["cat", "--", path + "/SOURCE_SHA"], art).out.strip()
            want = art["git_sha"]
        elif art["kind"] == "app":
            key = "CFBundleShortVersionString" if art.get("version") else "TrustySourceCommit"
            want = art.get("version") or art["git_sha"]
            got = self.remote("host-version", ["plutil", "-extract", key, "raw", "-o", "-",
                                                path + "/Contents/Info.plist"], art).out.strip()
        else:
            want = art["version"]
            first = (self.remote("host-version", [path, "--version"], art).out.splitlines() or [""])[0]
            got = want if (first.strip() == want or want in first.split()) else first.strip()
        if got != want:
            self.log("host-version", False, artifact=art["name"], check="mismatch")
            raise StepFailed("host-version", "%s: host copy reports %r, expected %r" % (art["name"], got, want))

    def verify_host_copy(self, art, path):
        if art["kind"] != "folder":
            self.check_signature("host-signature", art, path, self.host)
        self.check_version(art, path)

    # restart and health
    def restart(self, label):
        """kickstart -k, or for restart bootstrap: bootout, wait until gone, bootstrap once."""
        opts, target = self.label_opts.get(label, {}), "gui/%s/%s" % (self.uid, label)
        if opts.get("restart", "kickstart") == "kickstart":
            self.remote("kickstart", ["launchctl", "kickstart", "-k", target])
            return
        self.remote("bootout", ["launchctl", "bootout", target], check=False)
        for attempt in range(opts.get("bootout_wait", 30)):
            if self.runner.run(["launchctl", "print", target], host=self.host).rc != 0:
                break
            self.sleep(1)
        else:
            raise StepFailed("bootout", "%s is still loaded after bootout" % label)
        self.remote("bootstrap", ["launchctl", "bootstrap", "gui/%s" % self.uid, opts["plist"]])

    def restart_and_check(self):
        """Restart and check every label, then each artifact's `health` argv.

        Test: `test_no_restart_installs_with_zero_labels_and_no_launchctl`.
        """
        for label in self.labels:
            self.restart(label)
        for label in self.labels:
            for attempt in range(HEALTH_TRIES):
                res = self.runner.run(["launchctl", "print", "gui/%s/%s" % (self.uid, label)], host=self.host)
                if res.rc == 0 and re.search(r"^\s*state = running\s*$", res.out, re.M):
                    break
                if attempt + 1 < HEALTH_TRIES:
                    self.sleep(1)
            else:
                self.log("health", False, label=label)
                raise StepFailed("health", "%s is not running after kickstart" % label)
            self.log("health", True, label=label)
        for art in self.arts:
            if art.get("health"):
                self.remote("health", art["health"], art, timeout=60)

    # host state
    def snapshot(self, paths):
        """{path: inode or None} on the host in one call; any rc but 0 raises (never "absent")."""
        res = self.runner.run(["sh", "-c", PROBE, "sh"] + list(paths), host=self.host)
        lines = res.out.split()
        if res.rc != 0 or len(lines) != len(paths) or not all(x == "-" or x.isdigit() for x in lines):
            self.log("probe", False, rc=res.rc)
            raise StepFailed("probe", "cannot read the state of %d path(s) on %s (rc %d)"
                             % (len(paths), self.host, res.rc))
        return {p: (None if x == "-" else int(x)) for p, x in zip(paths, lines)}

    def apply(self, step, art, moves, done, undone):
        """Run `moves` as one all-or-nothing host script; then "done", "undone" or "unknown".

        What: rc 0 is done. Any other rc (ssh 255 too) is decided by the inodes at the
          paths of `done`: matching `done`, or `undone`, else unknown.
        Test: `test_a_move_that_completes_but_returns_255_is_probed`.
        """
        res = self.runner.run(["sh", "-c", moves_script(moves)], host=self.host)
        self.log(step, res.rc == 0, rc=res.rc, artifact=art["name"])
        if res.rc == 0:
            return "done", res
        try:
            now = self.snapshot(list(done))
        except StepFailed:
            return "unknown", res
        state = next((name for name, want in (("done", done), ("undone", undone))
                      if all(now[p] == want[p] for p in want)), "unknown")
        self.log(step + "-probe", state != "unknown", artifact=art["name"], state=state)
        return state, res

    def apply_swap(self, art, moves, back, old, new, keys):
        state, res = self.apply("swap", art, moves, done=new, undone=old)
        if state == "done":
            self.swapped.append((art, back, {k: old[k] for k in keys}, {k: new[k] for k in keys}))
        elif state == "undone":
            raise StepFailed("swap", "%s: the swap did not complete (rc %d); the host undid it"
                             % (art["name"], res.rc))
        else:
            raise NeedsPerson("swap", "%s: after rc %d the install is neither the old nor the new build"
                              % (art["name"], res.rc))

    # release
    def swap_in(self, art):
        """Current -> previous/ (older previous -> staging), staged -> install, in one host step."""
        d = self.dirs(art)
        i, p, s, o = art["install"], d["prev"], d["staged"], d["older"]
        snap = self.snapshot([i, p, s, o])
        if snap[s] is None or snap[o] is not None:
            raise StepFailed("swap", "%s: no staged copy, or %s is in the way" % (art["name"], o))
        moves, back = [], [(i, d["failed"])]
        if snap[i] is not None:
            if snap[p] is not None:
                moves.append((p, o))
            moves.append((i, p))
            back.append((p, i))
            if snap[p] is not None:
                back.append((o, p))
        moves.append((s, i))
        had = snap[i] is not None
        new = {i: snap[s], p: snap[i] if had else snap[p], s: None, o: snap[p] if had else None}
        self.apply_swap(art, moves, back, snap, new, [i, p, o])

    def restore(self):
        """Undo every swap, newest first; stop at the first one not confirmed restored."""
        while self.swapped:
            art, back, old, new = self.swapped[-1]
            state, res = self.apply("restore", art, back, done=old, undone=new)
            if state != "done":
                raise NeedsPerson("restore", "%s: restore %s (rc %d, %s); the host is left as found"
                                  % (art["name"], state, res.rc, res.err.strip()[:120]))
            self.swapped.pop()

    def cleanup(self):
        for stage in sorted({self.dirs(a)["stage"] for a in self.arts}):
            assert "/.release-" in stage
            self.remote("cleanup", ["rm", "-rf", "--", stage], check=False)

    def release(self):
        self.local_checks()
        self.role_check()
        self.host_uid()
        try:
            for art in self.arts:
                d = self.dirs(art)
                self.remote("stage", ["mkdir", "-p", d["stage"], d["prev_dir"]], art)
                res = self.runner.pipe(["ditto", "-c", "-k", "--sequesterRsrc", "--keepParent", art["local"], "-"],
                                       self.host, ["ditto", "-x", "-k", "-", d["stage"]])
                self.log("copy", res.rc == 0, artifact=art["name"], rc=res.rc)
                if res.rc != 0:
                    raise StepFailed("copy", "%s: ditto to %s exited %d" % (art["name"], self.host, res.rc))
                local_name = os.path.basename(art["local"].rstrip("/"))
                if local_name != d["name"]:
                    self.remote("stage", ["mv", "--", d["stage"] + "/" + local_name, d["staged"]], art)
                self.verify_host_copy(art, d["staged"])
        except (StepFailed, SystemExit):
            self.cleanup()
            raise
        return self.finish(self.swap_in)

    # rollback
    def swap_previous(self, art):
        """install -> staging, previous -> install, staging -> previous, in one host step."""
        d = self.dirs(art)
        i, p, s = art["install"], d["prev"], d["staged"]
        snap = self.snapshot([i, p, s])
        moves = [(i, s), (p, i), (s, p)]
        self.apply_swap(art, moves, moves, snap, {i: snap[p], p: snap[i], s: None}, [i, p, s])

    def rollback(self):
        self.role_check()
        self.host_uid()
        for art in self.arts:
            d = self.dirs(art)
            snap = self.snapshot([art["install"], d["prev"], d["staged"]])
            if snap[art["install"]] is None or snap[d["prev"]] is None or snap[d["staged"]] is not None:
                self.log("rollback-check", False, artifact=art["name"], path=d["prev"])
                raise StepFailed("rollback-check", "%s: no previous build or no install on the host" % art["name"])
            if art["kind"] != "folder":
                self.check_signature("host-signature", art, d["prev"], self.host)
        for art in self.arts:
            self.remote("stage", ["mkdir", "-p", self.dirs(art)["stage"]], art)
        return self.finish(self.swap_previous)

    # signals
    def on_signal(self, signum):
        """While the host is being changed a signal waits for the step in flight."""
        if self.deferring:
            self.pending = signum
            return
        self.runner.stop()
        raise SystemExit(128 + signum)

    def checkpoint(self):
        if self.pending:
            sig, self.pending = self.pending, None
            raise StepFailed("signal", "stopped by signal %d" % sig)

    def finish(self, swap):
        self.deferring = True
        try:
            try:
                for art in self.arts:
                    swap(art)
                    self.checkpoint()
                self.restart_and_check()
                self.checkpoint()
            except NeedsPerson as exc:
                return self.needs_person(exc)
            except StepFailed as exc:
                if not self.swapped:  # the first swap did not happen: no restore, no restart
                    self.cleanup()
                    self.out("FAILED at step %s: %s; nothing was swapped, host unchanged" % (exc.step, exc))
                    return 1
                try:
                    self.restore()
                except NeedsPerson as again:
                    return self.needs_person(again, exc)
                return self.after_restore(exc)
            self.cleanup()
            return 0
        finally:
            self.deferring = False

    def needs_person(self, exc, first=None):
        cause = " after %s" % first if first else ""
        self.out("FAILED at step %s: %s%s; check %s by hand" % (exc.step, exc, cause, self.host))
        return 3

    def after_restore(self, exc):
        try:
            self.restart_and_check()
            state = "restored" if self.no_restart else "restored and restarted"
        except StepFailed as again:
            state = "restored, but the restart check failed too (%s)" % again
        self.cleanup()
        self.out("FAILED at step %s: %s; %s" % (exc.step, exc, state))
        return 1


def read_text(path):
    try:
        with open(path, encoding="utf-8") as fh:
            return fh.read().strip()
    except OSError:
        return None


def parse_json(text):
    try:
        return json.loads(text)
    except ValueError:
        return None


def plan_lines(args, manifest, stamp):
    """Every step a release or rollback would take; runs nothing."""
    lines = ["plan: %s on %s (stamp %s); nothing is run" % (args.mode, args.host, stamp)]
    role = manifest["role"]
    if args.mode == "release":
        for art in manifest["artifacts"]:
            lines.append("local: check %s (%s) %s" % (art["name"], art["kind"], art["local"]))
    ask = "%s plan role --json, else " % role["ta"] if role.get("ta") else ""
    lines.append("host: %sread %s, require prod or dev" % (ask, role_file(role)))
    for art in manifest["artifacts"]:
        parent = os.path.dirname(art["install"])
        if args.mode == "release":
            checks = "SOURCE_SHA" if art["kind"] == "folder" else "signature and version"
            lines.append("host: ditto %s -> %s/.release-%s/, verify %s"
                         % (art["local"], parent, stamp, checks))
            lines.append("host: %s -> %s/previous/, new build -> %s" % (art["install"], parent, art["install"]))
        else:
            lines.append("host: swap %s and %s/previous/" % (art["install"], parent))
    for label in args.label:
        opts = manifest["labels"].get(label, {})
        if opts.get("restart", "kickstart") == "bootstrap":
            how = "bootout gui/<uid>/%s, wait, bootstrap gui/<uid> %s" % (label, opts["plist"])
        else:
            how = "kickstart -k gui/<uid>/%s" % label
        lines.append("host: launchctl %s, then state = running" % how)
    if args.no_restart:
        lines.append("host: --no-restart, no launchctl call")
    for art in manifest["artifacts"]:
        if art.get("health"):
            lines.append("host: health %s" % " ".join(art["health"]))
    lines.append("on failure after the swap: restore, restart, exit 1")
    return lines


def parse_args(argv):
    ap = argparse.ArgumentParser(description="Release signed builds to the production host.")
    ap.add_argument("mode", nargs="?", default="plan", choices=("plan", "release", "rollback"))
    ap.add_argument("--host", required=True, help="ssh alias of the production host")
    ap.add_argument("--manifest", required=True)
    ap.add_argument("--label", action="append", default=[], help="launchd label to restart; repeat")
    ap.add_argument("--no-restart", action="store_true",
                    help="install and run the health commands only; no launchctl, no --label")
    ap.add_argument("--yes", action="store_true", help="required for release and rollback")
    ap.add_argument("--log", help="JSON-lines log path (release/rollback default: ./ta-release-<stamp>.jsonl)")
    ap.add_argument("--plan-of", choices=("release", "rollback"), default="release",
                    help="which mode plan describes")
    return ap.parse_args(argv)


def main(argv=None, runner=None, stamp=None, sleep=time.sleep, out=print):
    try:
        args = parse_args(argv)
    except SystemExit as exc:
        return 2 if exc.code else 0
    stamp = stamp or utc_stamp()
    try:
        if not NAME_RE.match(args.host):
            raise Refused("--host must be an ssh alias: %s" % args.host)
        if args.no_restart and args.label:
            raise Refused("--no-restart takes no --label")
        if not args.label and not args.no_restart:
            raise Refused("at least one --label is required, or --no-restart")
        for label in args.label:
            if not NAME_RE.match(label):
                raise Refused("invalid launchd label: %s" % label)
        if args.mode != "plan" and not args.yes:
            raise Refused("%s changes the host; pass --yes" % args.mode)
        manifest = load_manifest(args.manifest)
    except Refused as exc:
        out("REFUSED: %s" % exc)
        return 2
    if args.mode == "plan":
        args.mode = args.plan_of
        for line in plan_lines(args, manifest, stamp):
            out(line)
        return 0
    runner = runner or Runner()
    log_path = args.log or "ta-release-%s.jsonl" % stamp
    rel = Release(args, manifest, runner, log_path, stamp, sleep=sleep, out=out)

    saved = {sig: signal.signal(sig, lambda signum, _f: rel.on_signal(signum)) for sig in SIGNALS}
    try:
        code = rel.release() if args.mode == "release" else rel.rollback()
    except Refused as exc:
        out("REFUSED: %s" % exc)
        return 2
    except StepFailed as exc:
        out("FAILED at step %s: %s; the host was not changed" % (exc.step, exc))
        return 1
    finally:
        for sig, handler in saved.items():
            signal.signal(sig, handler)
    if code == 0:
        out("%s done on %s; log %s" % (args.mode, args.host, log_path))
    return code


if __name__ == "__main__":
    sys.exit(main())
