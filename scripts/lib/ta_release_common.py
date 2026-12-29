"""Shared parts of scripts/ta-release-to-host.py: manifest, never-copy, role, runner.

What: load_manifest checks the manifest; never_copy_hit and walk_never_copy refuse a
  never-copy path; role_word reads the plan host role the way
  crates/trusty-assistants/src/plan/role.rs does; Runner runs local and ssh commands
  and records each child it starts.
Test: scripts/test_ta_release_to_host.py
"""

import datetime
import fnmatch
import json
import os
import re
import shlex
import subprocess

# #6: never copied; matched per path component, case-insensitive.
NEVER_COPY = ("owner-token*", "*.sealed", "*keychain*", ".aws", ".gworkspace-mcp",
              ".env*", "tokens", "tokens.*")
NEVER_COPY_PAIRS = ((".config", "gcloud"),)
# plan/role.rs ROLE_FILE in the ta data dir, resolve_data_dir_no_create("trusty-agents"):
# on macOS relative to the host home, where ssh starts its commands; role.data_dir
# in the manifest is the host's TRUSTY_DATA_DIR_OVERRIDE base when it sets one.
ROLE_FILE = "plan-host-role"
AGENTS_APP = "trusty-agents"
DEFAULT_ROLE_FILE = "Library/Application Support/%s/%s" % (AGENTS_APP, ROLE_FILE)
ROLES = ("prod", "dev")
RESTARTS = ("kickstart", "bootstrap")
NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")
SHA_RE = re.compile(r"^[0-9a-f]{40}$")
# Note: any Developer ID Application authority passes; the Team ID is not pinned.
DEV_ID = "Authority=Developer ID Application"
HEALTH_TRIES = 10


class Refused(Exception):
    """Bad usage or input: exit 2, nothing touched."""


class StepFailed(Exception):
    """A check or step failed; carries the step name."""

    def __init__(self, step, detail):
        super().__init__("%s: %s" % (step, detail))
        self.step = step


class NeedsPerson(StepFailed):
    """The host's state is not the old one nor the new one, or is unknown: exit 3."""


# `sh -c PROBE sh <paths>`: one line per path, its inode or "-" when absent.
PROBE = ('for p in "$@"; do if [ -e "$p" ] || [ -L "$p" ]; then stat -f %i -- "$p" || exit 3; '
         'else echo -; fi; done')


def remote_command(argv):
    """The one string ssh hands the host's shell; each argument is quoted whole."""
    return " ".join(shlex.quote(a) for a in argv)


def moves_script(moves):
    """`sh -c` text doing `moves` [(src, dst)] in order, all or nothing on the host.

    Why: a signal or a dropped ssh between two moves of a swap must not leave the
      install path empty (#14729). The host side undoes itself.
    What: each move sets its flag, refuses an existing dst (mv would move into it),
      then renames. A failed move, or HUP, INT, TERM or PIPE, runs undo: newest
      first, a flagged move whose dst exists and src does not is moved back. Exit 0
      done; 70 signalled and undone; 72 a move failed and undone; 75 undo failed.
      SIGKILL cannot be trapped; the caller's inode probe covers that case.
    Test: `test_a_signal_mid_swap_leaves_the_old_or_the_new_install`.
    """
    q = shlex.quote
    undo = ["if [ \"$f%d\" = 1 ] && [ -e %s ] && ! [ -e %s ]; then mv -- %s %s || exit 75; fi"
            % (i, q(dst), q(src), q(dst), q(src)) for i, (src, dst) in reversed(list(enumerate(moves)))]
    lines = ["undo() { trap '' HUP INT TERM PIPE; %s; }" % "; ".join(undo)]
    lines += ["f%d=0" % i for i in range(len(moves))]
    lines.append("trap 'undo; exit 70' HUP INT TERM PIPE")
    for i, (src, dst) in enumerate(moves):
        lines.append("f%d=1; { ! [ -e %s ] && ! [ -L %s ] && mv -- %s %s; } || "
                     "{ echo 'move %d of %d failed' >&2; undo; exit 72; }"
                     % (i, q(dst), q(dst), q(src), q(dst), i + 1, len(moves)))
    lines += ["trap - HUP INT TERM PIPE", "exit 0"]
    return "\n".join(lines) + "\n"


class Result:
    def __init__(self, rc, out="", err=""):
        self.rc, self.out, self.err = rc, out, err


class Runner:
    """Runs local and ssh commands; records every child so stop() signals only those."""

    def __init__(self):
        self.started = []

    def _spawn(self, argv, **kw):
        proc = subprocess.Popen(argv, **kw)
        self.started.append(proc)
        return proc

    def run(self, argv, host=None, timeout=120):
        if host is not None:
            argv = ["ssh", "-o", "BatchMode=yes", "--", host, remote_command(argv)]
        proc = self._spawn(argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                           stderr=subprocess.PIPE, text=True)
        try:
            out, err = proc.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.communicate()
            return Result(124, "", "timed out")
        return Result(proc.returncode, out, err)

    def pipe(self, local_argv, host, remote_argv, timeout=1800):
        """`local_argv | ssh host remote_argv`; rc is the first non-zero of the two."""
        src = self._spawn(local_argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE)
        remote = remote_command(remote_argv)
        dst = self._spawn(["ssh", "-o", "BatchMode=yes", "--", host, remote], stdin=src.stdout,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        src.stdout.close()
        try:
            _, err = dst.communicate(timeout=timeout)
            src.wait(timeout=60)
        except subprocess.TimeoutExpired:
            src.kill()
            dst.kill()
            return Result(124, "", "timed out")
        rc = src.returncode or dst.returncode
        return Result(rc, "", err.decode("utf-8", "replace"))

    def stop(self):
        # #7: only processes this script started and recorded; never by name.
        for proc in self.started:
            if proc.poll() is None:
                proc.terminate()


def utc_stamp():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")


def never_copy_hit(path):
    """The first never-copy pattern a path matches, else None."""
    parts = [p.lower() for p in path.split("/") if p]
    for part in parts:
        for pat in NEVER_COPY:
            if fnmatch.fnmatchcase(part, pat):
                return pat
    for a, b in NEVER_COPY_PAIRS:
        for i in range(len(parts) - 1):
            if parts[i] == a and parts[i + 1] == b:
                return a + "/" + b
    return None


def kind_of(art):
    """From the manifest alone: an .app, a source folder (git_sha), else a binary."""
    if art["local"].rstrip("/").endswith(".app"):
        return "app"
    return "folder" if art.get("git_sha") else "binary"


def load_manifest(path):
    """Parse and check the manifest; Refused names the first problem."""
    try:
        with open(path, encoding="utf-8") as fh:
            data = json.load(fh)
    except (OSError, ValueError) as exc:
        raise Refused("cannot read manifest %s: %s" % (path, exc))
    arts = data.get("artifacts") if isinstance(data, dict) else None
    if not isinstance(arts, list) or not arts:
        raise Refused("manifest has no artifacts list")
    seen = set()
    for art in arts:
        if not isinstance(art, dict):
            raise Refused("artifact is not an object: %r" % (art,))
        for key in ("name", "local", "install"):
            if not isinstance(art.get(key), str) or not art[key]:
                raise Refused("artifact needs %s: %r" % (key, art.get("name")))
        name, install = art["name"], art["install"]
        if not NAME_RE.match(name) or name in seen:
            raise Refused("artifact name invalid or repeated: %s" % name)
        seen.add(name)
        if not install.startswith("/") or ".." in install.split("/") or install.rstrip("/") == "":
            raise Refused("%s: install path must be absolute, without '..': %s" % (name, install))
        art["install"] = install.rstrip("/")
        if os.path.basename(art["install"]) in ("previous",) or \
                os.path.basename(art["install"]).startswith(".release-"):
            raise Refused("%s: install name is reserved: %s" % (name, install))
        # #14729: the real path too, so a symlink cannot hide a never-copy target.
        for key, path in (("local", art["local"]), ("local", os.path.realpath(art["local"])),
                          ("install", art["install"])):
            hit = never_copy_hit(path)
            if hit:
                raise Refused("%s: %s path matches never-copy pattern %s" % (name, key, hit))
        art["kind"] = kind_of(art)
        if art.get("git_sha") and not SHA_RE.match(str(art["git_sha"])):
            raise Refused("%s: git_sha must be 40 lower-case hex" % name)
        if art["kind"] == "binary" and not art.get("version"):
            raise Refused("%s: a binary needs version (a source folder needs git_sha)" % name)
        if art["kind"] == "app" and not (art.get("version") or art.get("git_sha")):
            raise Refused("%s: an .app needs version or git_sha" % name)
        health = art.get("health")
        if health is not None and (not isinstance(health, list) or not health
                                   or not all(isinstance(a, str) for a in health)):
            raise Refused("%s: health must be a list of strings" % name)
    role = data.get("role") or {}
    if not isinstance(role, dict):
        raise Refused("manifest role must be an object")
    for key in ("ta", "data_dir"):
        if key in role and (not isinstance(role[key], str) or not role[key].startswith("/")
                            or never_copy_hit(role[key])):
            raise Refused("manifest role.%s must be an absolute path" % key)
    return {"artifacts": arts, "role": role, "labels": load_labels(data.get("labels") or {})}


def load_labels(labels):
    """Per-label restart options: {label: {"restart": kickstart|bootstrap, "plist": path}}."""
    if not isinstance(labels, dict):
        raise Refused("manifest labels must be an object keyed by label")
    for label, opts in labels.items():
        if not NAME_RE.match(label) or not isinstance(opts, dict):
            raise Refused("manifest labels: invalid entry %r" % label)
        restart = opts.setdefault("restart", "kickstart")
        if restart not in RESTARTS:
            raise Refused("%s: restart must be kickstart or bootstrap, got %r" % (label, restart))
        plist = opts.get("plist")
        if restart == "bootstrap" and not (isinstance(plist, str) and plist.startswith("/")
                                           and plist.endswith(".plist")):
            raise Refused("%s: restart bootstrap needs an absolute plist path" % label)
        wait = opts.setdefault("bootout_wait", 30)
        if not isinstance(wait, int) or isinstance(wait, bool) or not 1 <= wait <= 600:
            raise Refused("%s: bootout_wait must be 1 to 600 seconds" % label)
    return labels


def role_file(role):
    """The role file path on the host, as plan/role.rs path_under resolves it."""
    base = role.get("data_dir")
    return "%s/%s/%s" % (base.rstrip("/"), AGENTS_APP, ROLE_FILE) if base else DEFAULT_ROLE_FILE


def role_word(text):
    """The role in a role file's text after a trim; None for empty or unknown (role.rs read)."""
    word = (text or "").strip()
    return word if word in ROLES else None


def role_from_json(text):
    """The role `ta plan role --json` reports, else None (unset, unknown, unparsable)."""
    try:
        view = json.loads(text)
    except ValueError:
        return None
    return view.get("role") if isinstance(view, dict) and view.get("role") in ROLES else None


def walk_never_copy(art):
    """#6: a folder or .app may not carry a never-copy file, nor a symlink leaving it.

    What: walks without following links; a symlink whose real target is outside
      the artifact's real path, or matches a never-copy pattern, is refused.
    Test: `test_never_copy_path_is_refused`.
    """
    if not os.path.isdir(art["local"]):
        return
    top = os.path.realpath(art["local"])
    for root, dirs, files in os.walk(art["local"]):
        for entry in dirs + files:
            full = os.path.join(root, entry)
            rel = os.path.relpath(full, art["local"])
            hit = never_copy_hit(rel)
            if not hit and os.path.islink(full):
                target = os.path.realpath(full)
                inside = target == top or target.startswith(top + os.sep)
                hit = never_copy_hit(target) or (None if inside else "a symlink out of the artifact")
            if hit:
                raise Refused("%s: %s inside %s matches never-copy pattern %s"
                              % (art["name"], rel, art["local"], hit))
