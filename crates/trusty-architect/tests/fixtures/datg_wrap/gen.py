"""Records the `datg-hook.sh` wrapper golden for tests/datg_wrap_parity.rs (#12298).

Run: python3 -I gen.py <Architect checkout> <freeze commit> > golden.json
Exports the Architect's scripts/ at the freeze commit (freeze_source.extract) and, per case, copies the
frozen `datg-hook.sh` into a fresh temp checkout `ck/scripts/` beside a STUB `datg.py` (prints the case's
scripted bytes, exits with its scripted code, writes the argv, stdin and selected environment it saw to
`ck/.stub/seen.json`). A STUB `tmux` in a temp `bin/` prints the case's session text, exits with its code
and records its argv. The real `datg.py` never runs and no tmux server is reached. The script runs as
`/bin/sh ck/scripts/datg-hook.sh <args>` with stdin the case's hook JSON and an environment built here
from nothing: PATH (stub bin, this python3's directory, /usr/bin, /bin), LC_ALL and LANG en_US.UTF-8,
plus the case's variables. The golden keeps, per case: the inputs, stdout, exit code, the spill file
(`.trusty-mpm/datg-session-start.txt`: its text, "<dir>" or null), what the stub saw (null when it did not
run) and the tmux argv (null when tmux did not run). No temp path is written. Every text is made up.
"""
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1:3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)

# The stub verb: never the real datg.py. Paths are relative to the stub's own file.
STUB_DATG = r'''import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
stdin = sys.stdin.buffer.read().decode("utf-8")
keys = ("DATG_SESSION", "CLAUDE_PROJECT_DIR", "DATG_PROJECT", "TMUX_PANE", "DATG_HOOK_CAP", "DATG_FULL")
seen = {"argv": sys.argv[1:], "stdin": stdin, "env": {k: os.environ.get(k) for k in keys}}
os.makedirs(os.path.join(here, "..", ".stub"), exist_ok=True)
with open(os.path.join(here, "..", ".stub", "seen.json"), "w", encoding="utf-8") as f:
    json.dump(seen, f, sort_keys=True)
with open(os.path.join(here, "datg.out"), "rb") as f:
    sys.stdout.buffer.write(f.read())
sys.stdout.flush()
sys.stderr.write("stub stderr: dropped by the wrapper\n")
with open(os.path.join(here, "datg.exit")) as f:
    sys.exit(int(f.read()))
'''

# The stub tmux: builtins plus cat only.
STUB_TMUX = '''#!/bin/sh
d=${0%/*}
printf '%s\\n' "$@" > "$d/tmux.argv"
cat "$d/tmux.out"
echo "stub tmux stderr" >&2
exit "$(cat "$d/tmux.exit")"
'''

HOOK_IN = json.dumps({"session_id": "s-1", "hook_event_name": "PreToolUse", "tool_name": "Agent",
                      "tool_input": {"prompt": "Task: zz-T01@1207 made-up dispatch"}})
START_IN = json.dumps({"session_id": "s-1", "hook_event_name": "SessionStart", "source": "startup"})
DENY = json.dumps({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny",
                                          "permissionDecisionReason": "DATG: no goal id in the dispatch"}})
STOP = json.dumps({"systemMessage": "DATG stamp: stale_il logged (made up)"})


def ctx(n, unit="r"):
    """A made-up context of exactly `n` code points, with a newline and a tab inside."""
    base = ("DATG rules\n\tline " + unit * n)
    return base[:n]


def start(context, ascii_=True, **extra):
    doc = {"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": context}}
    doc.update(extra)
    return json.dumps(doc, ensure_ascii=ascii_) + "\n"


PANE = {"TMUX_PANE": "%3"}
MATCH = ("tm-pm\n", 0)
# name, args, env, stdin, tmux (out, exit), datg (out, exit), spill setup
CASES = [
    ("no-session-name", [], {}, HOOK_IN, MATCH, (DENY + "\n", 0), "dir"),
    ("name-arg-no-pane", ["tm-pm"], {}, HOOK_IN, MATCH, (DENY + "\n", 0), "dir"),
    ("name-env-no-pane", [], {"DATG_SESSION": "tm-pm"}, HOOK_IN, MATCH, (DENY + "\n", 0), "dir"),
    ("empty-pane-is-no-pane", ["tm-pm"], {"TMUX_PANE": ""}, HOOK_IN, MATCH, (DENY + "\n", 0), "dir"),
    ("tmux-fails", ["tm-pm"], PANE, HOOK_IN, ("tm-pm\n", 1), (DENY + "\n", 0), "dir"),
    ("session-mismatch", ["tm-pm"], PANE, HOOK_IN, ("other\n", 0), (DENY + "\n", 0), "dir"),
    ("session-match-exports", ["tm-pm"], PANE, HOOK_IN, MATCH, (DENY + "\n", 0), "dir"),
    ("session-match-env-name", [], dict(PANE, DATG_SESSION="tm-pm"), HOOK_IN, MATCH, (DENY + "\n", 0), "dir"),
    ("session-arg-over-env", ["tm-pm"], dict(PANE, DATG_SESSION="other"), HOOK_IN, MATCH, (DENY + "\n", 0),
     "dir"),
    ("session-trailing-newlines", ["tm-pm"], PANE, HOOK_IN, ("tm-pm\n\n\n", 0), (DENY + "\n", 0), "dir"),
    ("session-trailing-space", ["tm-pm"], PANE, HOOK_IN, ("tm-pm \n", 0), (DENY + "\n", 0), "dir"),
    ("empty-name-arg-falls-to-env", [""], {"DATG_SESSION": "tm-pm"}, HOOK_IN, MATCH, (DENY + "\n", 0), "dir"),
    ("empty-env-name-unfiltered", [], {"DATG_SESSION": ""}, HOOK_IN, MATCH, (DENY + "\n", 0), "dir"),
    ("project-arg", ["", "local/il"], {}, HOOK_IN, MATCH, (DENY + "\n", 0), "dir"),
    ("project-env", [], {"DATG_PROJECT": "local/il"}, HOOK_IN, MATCH, (DENY + "\n", 0), "dir"),
    ("project-arg-over-env", ["", "a/b"], {"DATG_PROJECT": "c/d", "CLAUDE_PROJECT_DIR": "pre/set"}, HOOK_IN,
     MATCH, (DENY + "\n", 0), "dir"),
    ("project-unset-keeps-inherited", [], {"CLAUDE_PROJECT_DIR": "pre/set"}, HOOK_IN, MATCH, (DENY + "\n", 0),
     "dir"),
    ("empty-output", [], {}, HOOK_IN, MATCH, ("", 0), "dir"),
    ("newline-only-output", [], {}, HOOK_IN, MATCH, ("\n\n", 0), "dir"),
    ("pretooluse-deny", [], {}, HOOK_IN, MATCH, (DENY + "\n", 0), "dir"),
    ("pretooluse-crlf", [], {}, HOOK_IN, MATCH, (DENY + "\r\n", 0), "dir"),
    ("stop-output", [], {}, HOOK_IN, MATCH, (STOP + "\n", 0), "dir"),
    ("non-json-output", [], {}, HOOK_IN, MATCH, ("hello\nworld\n\n", 0), "dir"),
    ("non-json-carriage-returns", [], {}, HOOK_IN, MATCH, ("a\rb\r\nc\r\n", 0), "dir"),
    ("stub-exit-nonzero-with-output", [], {}, HOOK_IN, MATCH, (DENY + "\n", 3), "dir"),
    ("stub-exit-nonzero-no-output", [], {}, HOOK_IN, MATCH, ("", 2), "dir"),
    ("sessionstart-under-cap", [], {}, START_IN, MATCH, (start(ctx(3499)), 0), "dir"),
    ("sessionstart-at-cap", [], {}, START_IN, MATCH, (start(ctx(3500)), 0), "dir"),
    ("sessionstart-over-cap", [], {}, START_IN, MATCH, (start(ctx(3501)), 0), "dir"),
    ("sessionstart-over-cap-non-ascii", [], {}, START_IN, MATCH,
     (start(ctx(3600, "é😀"), ascii_=False), 0), "dir"),
    ("sessionstart-over-cap-ascii-escaped", [], {}, START_IN, MATCH, (start(ctx(3600, "é😀")), 0), "dir"),
    ("sessionstart-over-cap-other-keys", [], {}, START_IN, MATCH,
     ('{"systemMessage": "kept", "hookSpecificOutput": {"hookEventName": "SessionStart", "n": 1.0, '
      '"big": 123456789012345678901234567890, "e": 1e5, "additionalContext": "' + "x" * 3600 + '", '
      '"dup": 1, "dup": 2}, "z": [true, null, -0]}', 0), "dir"),
    ("sessionstart-crlf", [], {}, START_IN, MATCH, (start(ctx(3501)).replace("\n", "\r\n"), 0), "dir"),
    ("cap-override-lower", [], {"DATG_HOOK_CAP": "100"}, START_IN, MATCH, (start(ctx(101)), 0), "dir"),
    ("cap-override-higher", [], {"DATG_HOOK_CAP": "5000"}, START_IN, MATCH, (start(ctx(4000)), 0), "dir"),
    ("cap-override-empty", [], {"DATG_HOOK_CAP": ""}, START_IN, MATCH, (start(ctx(3501)), 0), "dir"),
    ("cap-override-bad", [], {"DATG_HOOK_CAP": "abc"}, START_IN, MATCH, (start(ctx(3501)), 0), "dir"),
    ("cap-override-lenient", [], {"DATG_HOOK_CAP": " +1_00\n"}, START_IN, MATCH, (start(ctx(101)), 0), "dir"),
    ("cap-override-negative", [], {"DATG_HOOK_CAP": "-5"}, START_IN, MATCH, (start(ctx(20)), 0), "dir"),
    ("cap-override-zero", [], {"DATG_HOOK_CAP": "0"}, START_IN, MATCH, (start(ctx(20)), 0), "dir"),
    ("cap-override-huge", [], {"DATG_HOOK_CAP": "9" * 30}, START_IN, MATCH, (start(ctx(3501)), 0), "dir"),
    ("spill-dir-missing", [], {}, START_IN, MATCH, (start(ctx(3501)), 0), "missing"),
    ("spill-is-a-directory", [], {}, START_IN, MATCH, (start(ctx(3501)), 0), "isdir"),
    ("spill-overwrites-stale", [], {}, START_IN, MATCH, (start(ctx(3501)), 0), "stale"),
    ("context-list-over-cap", [], {"DATG_HOOK_CAP": "2"}, START_IN, MATCH, (start([1, 2, 3]), 0), "stale"),
    ("context-list-under-cap", [], {"DATG_HOOK_CAP": "2"}, START_IN, MATCH, (start([1]), 0), "stale"),
    ("context-number", [], {"DATG_HOOK_CAP": "2"}, START_IN, MATCH, (start(12345), 0), "stale"),
    ("sessionstart-no-context", [], {}, START_IN, MATCH,
     (json.dumps({"hookSpecificOutput": {"hookEventName": "SessionStart"}}) + "\n", 0), "dir"),
    ("other-event-long-context", [], {}, START_IN, MATCH,
     (json.dumps({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit",
                                         "additionalContext": ctx(3600)}}) + "\n", 0), "dir"),
    ("top-level-list", [], {}, START_IN, MATCH, ("[" + start(ctx(3600)).strip() + "]\n", 0), "dir"),
    ("hook-output-not-object", [], {}, START_IN, MATCH, ('{"hookSpecificOutput": ["SessionStart"]}\n', 0),
     "dir"),
    ("json-then-extra-data", [], {}, START_IN, MATCH, (start(ctx(3600)) + "trailer\n", 0), "dir"),
]

SPILL = os.path.join(".trusty-mpm", "datg-session-start.txt")
STALE = "stale spill text from an earlier session " * 200


def write(path, data, mode=0o644):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data.encode("utf-8"))
    os.chmod(path, mode)


def run(name, args, env, stdin, tmux, datg, spill):
    tmp = tempfile.mkdtemp()
    ck, bindir = os.path.join(tmp, "ck"), os.path.join(tmp, "bin")
    script = os.path.join(ck, "scripts", "datg-hook.sh")
    os.makedirs(os.path.dirname(script))
    shutil.copyfile(os.path.join(SRC, "datg-hook.sh"), script)
    os.chmod(script, 0o755)
    write(os.path.join(ck, "scripts", "datg.py"), STUB_DATG)
    write(os.path.join(ck, "scripts", "datg.out"), datg[0])
    write(os.path.join(ck, "scripts", "datg.exit"), str(datg[1]))
    write(os.path.join(bindir, "tmux"), STUB_TMUX, 0o755)
    write(os.path.join(bindir, "tmux.out"), tmux[0])
    write(os.path.join(bindir, "tmux.exit"), str(tmux[1]))
    if spill in ("dir", "isdir"):
        os.makedirs(os.path.join(ck, ".trusty-mpm"))
    if spill == "isdir":
        os.makedirs(os.path.join(ck, SPILL))
    if spill == "stale":
        write(os.path.join(ck, SPILL), STALE)
    full_env = {"PATH": ":".join([bindir, os.path.dirname(sys.executable), "/usr/bin", "/bin"]),
                "LC_ALL": "en_US.UTF-8", "LANG": "en_US.UTF-8", **env}
    p = subprocess.run(["/bin/sh", script, *args], input=stdin.encode("utf-8"), env=full_env, cwd=tmp,
                       capture_output=True, timeout=30)
    sp = os.path.join(ck, SPILL)
    spill_after = "<dir>" if os.path.isdir(sp) else (open(sp, "rb").read().decode("utf-8")
                                                      if os.path.isfile(sp) else None)
    seen_p = os.path.join(ck, ".stub", "seen.json")
    seen = json.load(open(seen_p, encoding="utf-8")) if os.path.isfile(seen_p) else None
    argv_p = os.path.join(bindir, "tmux.argv")
    tmux_argv = open(argv_p, encoding="utf-8").read().splitlines() if os.path.isfile(argv_p) else None
    out = {"name": name, "args": args, "env": env, "stdin": stdin, "tmux": {"out": tmux[0], "exit": tmux[1]},
           "datg": {"out": datg[0], "exit": datg[1]}, "spill_setup": spill,
           "stdout": p.stdout.decode("utf-8"), "exit": p.returncode, "stderr": p.stderr.decode("utf-8"),
           "spill": spill_after, "seen": seen, "tmux_argv": tmux_argv}
    shutil.rmtree(tmp)
    assert tmp not in json.dumps(out), name
    assert out["stderr"] == "", (name, out["stderr"])
    return out


def main():
    cases = [run(*c) for c in CASES]
    source = freeze_source.source(CHECKOUT, FREEZE, ["datg-hook.sh"], SRC)
    stubs = {"datg.py": STUB_DATG, "tmux": STUB_TMUX, "stale_spill": STALE}
    json.dump({"source": source, "recorded_with": {"python": sys.version.split()[0]}, "stubs": stubs,
               "cases": cases}, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(os.path.dirname(SRC))


main()
