"""Records the init/doctor/architect-start goldens for tests/bootstrap_parity.rs (#12290 W3b-1).

Run: python3 -I gen.py <architect checkout> <freeze sha> <trusty-tools checkout> <bundled commit> > golden.json
Exports scripts/ at the freeze commit (freeze_source.py) for init.sh and doctor.sh, and (#12433)
python/trusty-architect/scripts at the bundled commit for architect-start.sh and architect_config.py, the
bundled copy being the source of truth for those two (`bundled_source`). It copies them
into each synthetic checkout <W>/scripts beside shell stand-ins for install-notify-hook.sh, start-fleet-poll.sh
and rc-restore.sh (each prints its argv and fails while <W>/<name>.fail exists) and a datg.py stand-in (fails
while <W>/datg.fail exists). A stub `tmux` on PATH answers `list-panes` and `has-session` from <W>/tmux, or from the
directory a leading `-S DIR` names (#12433: TMUX_SOCKET). A case may add environment variables. The
port's replay sets DATG_CMD to the shell stand-in datg.sh. Each case records the files, symlinks and
directories it starts from and, per run, the argv, stdout, stderr, exit code and every file, symlink and
directory under <W> after the run. A Python traceback is kept as its last line (the frames name the host's
Python install). Every session, project and text is made up.
#13749: the frozen init.sh and doctor.sh lift the PM guard by default; the product default is owner
ruling Dca A (lift only on --guard-lift or ARCHITECT_GUARD_LIFT=1, doctor reports it as INFO). Each
case is corrected for that one point after recording: dca_a.py, whose doc says what it rewrites.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402
sys.path.insert(0, HERE)
import dca_a  # noqa: E402

CHECKOUT, FREEZE, TOOLS, BUNDLED = sys.argv[1:5]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
BSRC = freeze_source.extract_bundled(TOOLS, BUNDLED)
FROZEN = ["init.sh", "doctor.sh"]
FROM_BUNDLE = ["architect-start.sh", "architect_config.py"]
RAN = FROZEN + FROM_BUNDLE
W_LEN = 72

TMUX = """#!/bin/sh
d="<W>/tmux"
if [ "$1" = -S ]; then d="$2"; shift 2; fi
case "$1" in
  list-panes) t="$3"; t="${t#=}"; [ -f "$d/panes/$t" ] || exit 1; cat "$d/panes/$t";;
  has-session) t="$3"; t="${t#=}"; [ -f "$d/has/$t" ];;
  *) exit 2;;
esac
"""


def stub(name):
    return (f"#!/bin/sh\necho \"{name} $*\"\n"
            f"if [ -f <W>/{name}.fail ]; then echo \"{name} boom\" >&2; exit 4; fi\nexit 0\n")


STATE = """# State

## Watch set
- tm-a (project a)
- tm-b
- <session> placeholder
-
- tm-c\ttab
## Other
- tm-z
"""

BASE = {
    "ARCHITECT.md": "# Architect\n", "AGENTS.md": "# Agents\n", "CLAUDE.md": "# Claude\n",
    ".claude/agents/architect.md": "a\n", ".claude/agents/improvement-curator.md": "b\n",
    ".claude/agents/token-optimizer.md": "c\n", ".claude/skills/architect-improvements/SKILL.md": "d\n",
    ".claude/skills/architect/references/architect-token-optimizer.md": "e\n",
    "templates/state.md": STATE, "templates/actions.md": "# Actions\n", "templates/goals.md": "# Goals\n",
    "templates/user.md": "# User\n", "templates/projects/_template.md": "# Project\n",
    "templates/owner/README.md": "# Owner\n", "templates/owner/process.md": "# Process\n",
    "templates/owner/.hidden.md": "hidden\n",
    "scripts/install-notify-hook.sh": stub("hook"), "scripts/start-fleet-poll.sh": stub("poll"),
    "scripts/rc-restore.sh": stub("rc"),
    "scripts/datg.py": "import os, sys\nsys.exit(1 if os.path.exists('datg.fail') else 0)\n",
    "datg.sh": "[ -f datg.fail ] && exit 1\nexit 0\n",
    "bin/tmux": TMUX,
    "tmux/panes/tm-a": "<W>/pa\n<W>/pa2\n", "tmux/panes/tm-b": "<W>/pb\n",
    "pa/.claude/settings.json": "{}\n", "pb/readme.txt": "b\n",
}
EXEC = ["bin/tmux", "scripts/install-notify-hook.sh", "scripts/start-fleet-poll.sh", "scripts/rc-restore.sh"]

GOOD_LOCAL = {"local/goals.md": "g\n", "local/user.md": "u\n", "local/improvements/ledger.jsonl": "",
              "local/improvements/rules.jsonl": "", "local/usage/ledger.jsonl": "", "local/.gitignore": "x\n",
              "owner/README.md": "o\n"}
GOOD_SETTINGS = {".claude/settings.json": json.dumps({"statusLine": {"padding": 0.0, "command": "<W>/scripts/statusline-tee.sh",
                                                                     "type": "command"},
                                                      "env": {"TRUSTY_MPM_PM_UNRESTRICTED": "1"}}) + "\n"}
GRANT = {"home/.trusty-mpm/config.toml": "[supervisor]\nprojects = [\"<W>\"]\n"}
ARCH_UP = {"tmux/has/tm-architect": ""}
POLL_UP = {"tmux/has/tm-architect-poll": ""}

I, D, S = "init.sh", "doctor.sh", "architect-start.sh"
CASES = [
    ("init-fresh", {}, [(I, []), (I, [])]),
    ("init-existing-settings", {".claude/settings.json": json.dumps(
        {"model": "opus", "statusLine": {"type": "command", "command": "/x/mine.sh"}, "env": {"OTHER": "y"}}),
        "local/state.md": "MINE\n"}, [(I, [])]),
    ("init-settings-complete", dict(GOOD_SETTINGS, **GRANT), [(I, [])]),
    ("init-settings-empty", {".claude/settings.json": "  \n", "inbox/briefs/keep.txt": "k\n"}, [(I, [])]),
    ("init-settings-null-statusline", {".claude/settings.json": "{\"statusLine\": null, \"env\": {\"TRUSTY_MPM_PM_UNRESTRICTED\": 1}}"},
     [(I, [])]),
    ("init-hook-fails", {"hook.fail": ""}, [(I, [])]),
    ("init-start", dict(ARCH_UP, **POLL_UP, **GRANT), [(I, ["--start"])]),
    ("init-start-not-running", {}, [(I, ["--start", "--other"])]),
    ("init-missing-owner-templates", {"templates/owner/README.md": None, "templates/owner/process.md": None,
                                      "templates/owner/.hidden.md": None}, [(I, [])]),
    ("init-missing-template", {"templates/goals.md": None}, [(I, [])]),
    ("doctor-complete", dict(GOOD_LOCAL, **GOOD_SETTINGS, **GRANT, **POLL_UP), [(D, ["--no-host"]), (D, [])]),
    ("doctor-empty", {}, [(D, ["--no-host"]), (D, [])]),
    ("doctor-settings-shapes", dict(GOOD_LOCAL, **{".claude/settings.json": json.dumps(
        {"env": {"TRUSTY_MPM_PM_UNRESTRICTED": 1}, "statusLine": {"command": ["statusline-tee.sh"]}})}), [(D, ["--no-host"])]),
    ("doctor-settings-corrupt", dict(GOOD_LOCAL, **{".claude/settings.json": "{oops"}), [(D, ["--no-host"])]),
    ("doctor-datg-fails", dict(GOOD_LOCAL, **GOOD_SETTINGS, **{"datg.fail": ""}), [(D, ["--no-host"])]),
    ("start-running", ARCH_UP, [(S, []), (S, ["--rc"])]),
    ("start-not-running", {}, [(S, []), (S, ["--rc"])]),
    # #12433: the bundled copy's cadence, session name, socket and config refusal.
    ("start-poll-interval", dict(ARCH_UP, **{"local/architect.json": "{\"poll_interval_s\": 45}\n"}), [(S, [])]),
    ("start-config-broken", dict(ARCH_UP, **{"local/architect.json": "{\"poll_interval_s\": 0}\n"}),
     [(S, ["--rc"])]),
    ("start-config-not-json", {"local/architect.json": "{oops\n"}, [(S, [])]),
    ("start-session-env", {"tmux/has/tm-other": ""}, [(S, ["--rc"])], {"ARCHITECT_SESSION": "tm-other"}),
    ("start-session-empty", ARCH_UP, [(S, [])], {"ARCHITECT_SESSION": ""}),
    ("start-socket", {"sock/has/tm-architect": ""}, [(S, ["--rc"])], {"TMUX_SOCKET": "<W>/sock"}),
    ("start-poll-fails", dict(ARCH_UP, **{"poll.fail": ""}), [(S, [])]),
    ("init-start-poll-fails", dict(ARCH_UP, **{"poll.fail": ""}), [(I, ["--start"])]),
    # Departures: the port answers differently on purpose (see tests/bootstrap_parity.rs).
    ("init-settings-null-env", {".claude/settings.json": "{\"env\": null}"}, [(I, [])]),
    ("init-settings-corrupt", {".claude/settings.json": "{oops"}, [(I, [])]),
    ("start-rc-fails", dict(ARCH_UP, **{"rc.fail": ""}), [(S, ["--rc"])]),
    ("start-poll-missing", {"scripts/start-fleet-poll.sh": None}, [(S, [])]),
]

ENV = {"PATH": "<W>/bin:/usr/bin:/bin", "HOME": "<W>/home"}


def padded(base):
    w = os.path.join(base, "w" * (W_LEN - len(base) - 1))
    os.makedirs(w)
    return w


def snapshot(root):
    files, links, dirs = {}, {}, []
    for d, dnames, fnames in os.walk(root):
        rel_d = os.path.relpath(d, root)
        for n in list(dnames):
            p = os.path.join(d, n)
            if os.path.islink(p):
                links[os.path.relpath(p, root)] = os.readlink(p)
                dnames.remove(n)
            elif n != "__pycache__":
                dirs.append(os.path.relpath(p, root))
        if "__pycache__" in dnames:
            dnames.remove("__pycache__")
        for n in fnames:
            p = os.path.join(d, n)
            rel = os.path.normpath(os.path.join(rel_d, n))
            if rel in ("scripts/" + x for x in RAN):
                continue
            if os.path.islink(p):
                links[rel] = os.readlink(p)
                continue
            with open(p, encoding="utf-8") as fh:
                files[rel] = fh.read()
    return {"files": files, "links": links, "dirs": sorted(dirs)}


def scrub_tree(t, w):
    s = lambda x: x.replace(w, "<W>")  # noqa: E731
    return {"files": {k: s(v) for k, v in t["files"].items()}, "links": {k: s(v) for k, v in t["links"].items()},
            "dirs": t["dirs"]}


def run(w, script, argv, extra_env):
    env = {k: v.replace("<W>", w) for k, v in dict(ENV, **extra_env).items()}
    env["PATH"] = env["PATH"].replace("/usr/bin", os.path.dirname(sys.executable) + ":/usr/bin", 1)
    p = subprocess.run([os.path.join(w, "scripts", script), *argv], capture_output=True, text=True, env=env, cwd=w)
    scrub = lambda s: s.replace(w, "<W>")  # noqa: E731
    err = p.stderr
    if err.startswith("Traceback"):  # keep the exception line only: the frames name this host's Python install
        err = err.strip().splitlines()[-1] + "\n"
    return {"script": script, "args": argv, "stdout": scrub(p.stdout), "stderr": scrub(err), "code": p.returncode,
            "tree": scrub_tree(snapshot(w), w)}


def main():
    cases = []
    for name, extra, runs, *case_env in CASES:
        case_env = case_env[0] if case_env else {}
        w = padded(os.path.realpath(tempfile.mkdtemp()))
        files = dict(BASE)
        for k, v in extra.items():
            if v is None:
                files.pop(k, None)
            else:
                files[k] = v
        for rel, text in files.items():
            p = os.path.join(w, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as f:
                f.write(text.replace("<W>", w))
        for rel in EXEC:
            if os.path.exists(os.path.join(w, rel)):
                os.chmod(os.path.join(w, rel), 0o755)
        for s in FROZEN:
            shutil.copy2(os.path.join(SRC, s), os.path.join(w, "scripts", s))
        for s in FROM_BUNDLE:
            shutil.copy2(os.path.join(BSRC, s), os.path.join(w, "scripts", s))
        start = scrub_tree(snapshot(w), w)
        case = {"name": name, "start": start, "exec": EXEC, "env": case_env,
                "runs": [run(w, s, a, case_env) for s, a in runs]}
        dca_a.correct(case)  # #13749: the recording lifts the guard by default; Dca A does not
        cases.append(case)
        shutil.rmtree(os.path.dirname(w))
    source = freeze_source.source(CHECKOUT, FREEZE, FROZEN, SRC)
    bundled = freeze_source.bundled_source(TOOLS, BUNDLED, FROM_BUNDLE)
    json.dump({"source": source, "bundled_source": bundled, "env": ENV, "w_len": W_LEN, "cases": cases}, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")


main()
