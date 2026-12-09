"""Records the `datg` stamp and hook-warning golden for tests/stamp_parity.rs (#12298 S3 slice 2).

Run: python3 -I gen.py <Architect checkout> <freeze commit> > golden.json
Exports the Architect's scripts/ at the freeze commit once (freeze_source.extract) and imports datg from it.
`datg.now_iso` is fixed to the case's clock. Each file-touching case writes its SYNTHETIC files under a fresh
temp dir (a project at `{tmp}/proj`, a transcript at `{tmp}/t.jsonl`); a file is text, `{"hex": ...}` bytes,
or `{"dir": true}`. Recorded per group, each call as {ok: value} or {error: the exception's last traceback line}:
`_to_epoch(text)`; `_read_json(path)`; `_stamp_path(project)` with and without a per-PM session directory;
`turn_tools(path, tail_bytes)`; `log_hook_warning(project, msg)` and `stamp_turn(project, payload, now)`, each
with the text it printed on stderr and every file left in the ledger directory afterwards. The temp dir is
written as `{tmp}` in every recorded text, a value `_read_json`, `turn_tools` or `stamp_turn` returns is
kept as compact `json.dumps` text (key order and NaN survive), and the recording fails if it is left. Every text is made up.
"""
import contextlib
import io
import json
import os
import shutil
import sys
import tempfile
from datetime import datetime, timezone

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1:3]
for k in ("DATG_STATE_DIR", "DATG_SESSION", "TMUX_PANE"):
    os.environ.pop(k, None)
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
import datg  # noqa: E402

NOW = 1_796_256_000   # 2026-12-03T00:00Z
CLOCK = [NOW]
datg.now_iso = lambda: datetime.fromtimestamp(int(CLOCK[0]), timezone.utc).strftime("%Y-%m-%dT%H:%MZ")
DATG = "proj/.trusty-mpm/datg"
STATE = DATG + "/state.json"
STAMP = DATG + "/stamp.json"
LOG = DATG + "/log.jsonl"
T = "t.jsonl"


def state(v=3, **extra):
    return json.dumps({"code": "zq", "v": v, "next": {}, "goals": [], "items": [], "tasks": [], **extra})


def jl(*recs):
    return "".join(json.dumps(r, ensure_ascii=False) + "\n" for r in recs)


def user(content):
    return {"type": "user", "message": {"role": "user", "content": content}}


def asst(*blocks):
    return {"type": "assistant", "message": {"role": "assistant", "content": list(blocks)}}


def tool(name, **inp):
    return {"type": "tool_use", "id": "toolu_x", "name": name, "input": inp}


def bash(cmd):
    return tool("Bash", command=cmd)


RESULT = user([{"type": "tool_result", "tool_use_id": "toolu_x", "content": "ok"}])

TO_EPOCH = ["1796256000", "0", "", "007", "１２３", "٣", "2026-12-03T00:00Z", "2026-12-03T00:00:59Z",
            "2026-12-03t00:00z", "2026-1-3T0:0Z", "2026-02-30T00:00Z", "2026-12-03T00:00:60Z",
            "2026-12-03 00:00", "2026-12-03T00:00Z ", "-5", "1.5", "later", "12a"]

READ_JSON = [
    ("missing", {}),
    ("object", {STAMP: '{"v": 2, "stale_turns": 1}'}),
    ("list", {STAMP: "[1, 2]"}),
    ("string", {STAMP: '"x"'}),
    ("malformed", {STAMP: '{"v": '}),
    ("empty", {STAMP: ""}),
    ("bad-utf8", {STAMP: {"hex": "7b2276223a2231ff227d"}}),
    ("bom", {STAMP: {"hex": "efbbbf7b7d"}}),
    ("nan", {STAMP: '{"v": NaN, "x": 1}'}),
    ("repeated-key", {STAMP: '{"v": 1, "w": 2, "v": 3}'}),
    ("directory", {STAMP: {"dir": True}}),
]

TURN_TOOLS = [
    ("missing", {}, 2_000_000),
    ("directory", {T: {"dir": True}}, 2_000_000),
    ("empty", {T: ""}, 2_000_000),
    ("last-turn-only", {T: jl(user("first"), asst(tool("Edit", file_path="a")), RESULT, user("second"),
                              asst({"type": "text", "text": "hi"}, bash("ls")), RESULT,
                              asst(tool("Write", file_path="b"), tool("Read", file_path="c")))}, 2_000_000),
    ("text-block-ends-turn", {T: jl(asst(bash("git push")), user([{"type": "text", "text": "x"}]),
                                    asst(bash("ls")))}, 2_000_000),
    ("tool-result-continues", {T: jl(user("go"), asst(bash("git push")), RESULT, asst(bash("ls")))}, 2_000_000),
    ("non-dict-user-blocks-continue", {T: jl(user("go"), asst(bash("git push")), user(["text", 3]),
                                             asst(bash("ls")))}, 2_000_000),
    ("empty-user-string-ends-turn", {T: jl(asst(bash("git push")), user(""), asst(bash("ls")))}, 2_000_000),
    ("user-no-message-continues", {T: jl(asst(bash("git push")), {"type": "user"}, asst(bash("ls")))},
     2_000_000),
    ("falsy-message", {T: jl(asst(bash("git push")), {"type": "user", "message": None},
                             {"type": "assistant", "message": []}, asst(bash("ls")))}, 2_000_000),
    ("assistant-string-content", {T: jl(user("go"), {"type": "assistant", "message": {"content": "x"}},
                                        asst(bash("ls")))}, 2_000_000),
    ("non-dict-and-non-tool-blocks", {T: jl(user("go"), asst("x", {"type": "tool_use"}, 4, {"name": "Edit"}))},
     2_000_000),
    ("garbage-and-blank-lines", {T: "not json\n\n" + jl(user("go")) + "{bad\n" + jl(asst(bash("ls")))},
     2_000_000),
    ("crlf", {T: jl(user("go"), asst(bash("ls"))).replace("\n", "\r\n")}, 2_000_000),
    ("line-separator-splits", {T: jl(user("go"), asst(bash("echo   git push")), asst(bash("ls")))},
     2_000_000),
    ("bad-utf8", {T: {"hex": jl(user("go")).encode().hex() + "ff0a" + jl(asst(bash("ls"))).encode().hex()}},
     2_000_000),
    ("bad-utf8-in-string", {T: {"hex": jl(user("go"), asst(bash("ls Z"))).encode().replace(b"Z", b"\xe2\x82").hex()}},
     2_000_000),
    ("tail-drops-partial-line", {T: jl(asst(bash("git push")), user("go"), asst(bash("ls")))}, 120),
    ("tail-without-newline", {T: jl(user("go"), asst(bash("ls")))}, 10),
    ("tail-equal-size", {T: jl(user("go"), asst(bash("ls")))}, len(jl(user("go"), asst(bash("ls"))).encode())),
    ("list-line-raises", {T: jl(user("go")) + "[1]\n"}, 2_000_000),
    ("int-line-raises", {T: jl(user("go")) + "5\n"}, 2_000_000),
    ("null-line-raises", {T: jl(user("go")) + "null\n"}, 2_000_000),
    ("string-message-raises", {T: jl(user("go"), {"type": "assistant", "message": "hi"})}, 2_000_000),
    ("list-message-raises", {T: jl(user("go"), {"type": "assistant", "message": [1]})}, 2_000_000),
]

HOOK_WARNING = [
    ("first-line", {STATE: state()}, None, "DATG: dispatch names no goal id."),
    ("appends", {STATE: state(), LOG: jl({"t": "2026-12-02T00:00Z", "id": "zq-T01", "ev": "open"})}, "pm-a",
     "DATG: two\nlines é"),
    ("log-is-directory", {STATE: state(), LOG: {"dir": True}}, None, "x"),
    ("no-ledger-directory", {"proj/keep": ""}, None, "x"),
]


def stamp_case(name, files, payload, now=NOW, session=None):
    return name, files, payload, now, session


P = {"transcript_path": "{tmp}/t.jsonl"}
EDIT = jl(user("go"), asst(tool("Edit", file_path="a")))
LS = jl(user("go"), asst(bash("ls -la")))


def cmd_turn(*cmds):
    return {STATE: state(), T: jl(user("go"), asst(*[bash(c) for c in cmds]))}


STAMP_TURN = [
    stamp_case("no-transcript", {STATE: state()}, {}),
    stamp_case("transcript-empty-path", {STATE: state()}, {"transcript_path": ""}),
    stamp_case("transcript-missing", {STATE: state()}, P),
    # #12298: `open()` raises TypeError on these before the lock; the stamp below must stay as it is.
    stamp_case("transcript-path-list", {STATE: state(v=4), STAMP: '{"v": 3, "stale_turns": 2, "changed_epoch": 100}'},
               {"transcript_path": [1]}),
    stamp_case("transcript-path-dict", {STATE: state(v=4), STAMP: '{"v": 3, "stale_turns": 2, "changed_epoch": 100}'},
               {"transcript_path": {"a": 1}}),
    stamp_case("transcript-path-float", {STATE: state(v=4), STAMP: '{"v": 3, "stale_turns": 2, "changed_epoch": 100}'},
               {"transcript_path": 1.5}),
    stamp_case("read-only-turn", {STATE: state(), T: LS}, P),
    stamp_case("edit-first-stale", {STATE: state(), T: EDIT}, P),
    stamp_case("edit-with-session", {STATE: state(), T: EDIT}, P, session="pm-a"),
    stamp_case("edit-float-now", {STATE: state(), T: EDIT}, P, now=NOW + 0.9),
    stamp_case("edit-again-keeps-position", {STATE: state(), T: EDIT,
                                             STAMP: '{"changed_epoch": 100, "v": 3, "stale_turns": 2}'}, P),
    stamp_case("unchanged-keeps-changed-epoch", {STATE: state(), T: LS,
                                                 STAMP: '{"v": 3, "stale_turns": 2, "changed_epoch": "x"}'}, P),
    stamp_case("changed-epoch-zero-dropped", {STATE: state(), T: LS,
                                              STAMP: '{"v": 3, "stale_turns": 1, "changed_epoch": 0}'}, P),
    stamp_case("newer-state-resets", {STATE: state(v=4), T: EDIT,
                                      STAMP: '{"v": 3, "stale_turns": 2, "changed_epoch": 100}'}, P),
    stamp_case("same-state-not-reset", {STATE: state(v=3), T: LS,
                                        STAMP: '{"v": 3, "stale_turns": 2, "changed_epoch": 100}'}, P),
    stamp_case("stamp-v-string", {STATE: state(v=4), T: EDIT, STAMP: '{"v": "3", "stale_turns": 1}'}, P),
    stamp_case("stamp-v-bool", {STATE: state(v=4), T: EDIT, STAMP: '{"v": true, "stale_turns": 1}'}, P),
    stamp_case("stamp-v-float", {STATE: state(v=4), T: EDIT, STAMP: '{"v": 3.0, "stale_turns": 1}'}, P),
    stamp_case("datg-write-resets", cmd_turn("python3 scripts/datg.py write --json x"), P),
    stamp_case("datg-and-git-is-ours", {**cmd_turn("git commit -m x; python3 datg.py stamp"),
                                        STAMP: '{"v": 3, "stale_turns": 5, "changed_epoch": 9}'}, P),
    stamp_case("stale-turns-string", {STATE: state(), T: EDIT, STAMP: '{"v": 3, "stale_turns": " 1_0 "}'}, P),
    stamp_case("stale-turns-float", {STATE: state(), T: EDIT, STAMP: '{"v": 3, "stale_turns": 2.9}'}, P),
    stamp_case("stale-turns-negative-float", {STATE: state(), T: EDIT, STAMP: '{"v": 3, "stale_turns": -2.9}'},
               P),
    stamp_case("stale-turns-true", {STATE: state(), T: EDIT, STAMP: '{"v": 3, "stale_turns": true}'}, P),
    stamp_case("stale-turns-unicode-digits", {STATE: state(), T: EDIT, STAMP: '{"v": 3, "stale_turns": "١٢"}'},
               P),
    stamp_case("stale-turns-signed", {STATE: state(), T: LS, STAMP: '{"v": 3, "stale_turns": "-7"}'}, P),
    stamp_case("stale-turns-bad-string", {STATE: state(), T: EDIT, STAMP: '{"v": 3, "stale_turns": "x"}'}, P),
    stamp_case("stale-turns-double-underscore", {STATE: state(), T: LS,
                                                 STAMP: '{"v": 3, "stale_turns": "1__0"}'}, P),
    stamp_case("stale-turns-list", {STATE: state(), T: EDIT, STAMP: '{"v": 3, "stale_turns": [1]}'}, P),
    stamp_case("stale-turns-object", {STATE: state(), T: EDIT, STAMP: '{"v": 3, "stale_turns": {"a": 1}}'}, P),
    stamp_case("stale-turns-nan", {STATE: state(), T: EDIT, STAMP: '{"v": 3, "stale_turns": NaN}'}, P),
    stamp_case("stale-turns-infinity", {STATE: state(), T: EDIT, STAMP: '{"v": 3, "stale_turns": -Infinity}'},
               P),
    stamp_case("stale-turns-falsy", {STATE: state(), T: EDIT, STAMP: '{"v": 3, "stale_turns": ""}'}, P),
    stamp_case("stamp-malformed", {STATE: state(), T: EDIT, STAMP: '{"v": 3,'}, P),
    stamp_case("stamp-list", {STATE: state(), T: EDIT, STAMP: '[3]'}, P),
    stamp_case("state-missing", {T: EDIT}, P),
    stamp_case("state-bad-shape", {STATE: '{"code": "zq", "v": 1}', T: EDIT}, P),
    stamp_case("log-is-directory", {STATE: state(), T: EDIT, LOG: {"dir": True}}, P),
    stamp_case("stamp-is-directory", {STATE: state(), T: EDIT, STAMP: {"dir": True}}, P),
    stamp_case("log-appended-after-old-lines", {STATE: state(), T: EDIT,
                                                LOG: jl({"t": "2026-12-02T00:00Z", "id": "zq-T01", "ev": "open"})},
               P),
    stamp_case("mutating-tools", {STATE: state(), T: jl(user("go"), asst(*[tool(n) for n in (
        "Read", "Grep", "MultiEdit")]))}, P),
    stamp_case("each-mutating-tool", {STATE: state(), T: jl(user("go"), asst(tool("NotebookEdit")), RESULT,
                                                            asst(tool("CronDelete")))}, P),
    stamp_case("agent-tool", {STATE: state(), T: jl(user("go"), asst(tool("Agent", prompt="x")))}, P),
    stamp_case("send-message-tool", {STATE: state(), T: jl(user("go"), asst(tool("SendMessage")))}, P),
    stamp_case("list-name-raises", {STATE: state(), T: jl(user("go"), asst({"type": "tool_use", "name": ["Edit"]}))},
               P),
    stamp_case("dict-name-raises", {STATE: state(), T: jl(user("go"), asst({"type": "tool_use", "name": {}}))}, P),
    stamp_case("list-name-after-edit", {STATE: state(), T: jl(user("go"), asst(
        tool("Edit"), {"type": "tool_use", "name": ["Edit"]}))}, P),
    stamp_case("bash-input-string-raises", {STATE: state(), T: jl(user("go"), asst(
        {"type": "tool_use", "name": "Bash", "input": "git push"}))}, P),
    stamp_case("other-input-string-ok", {STATE: state(), T: jl(user("go"), asst(
        {"type": "tool_use", "name": "Read", "input": "x"}))}, P),
    stamp_case("bash-input-falsy", {STATE: state(), T: jl(user("go"), asst(
        {"type": "tool_use", "name": "Bash", "input": []}))}, P),
    stamp_case("bash-command-list", {STATE: state(), T: jl(user("go"), asst(tool("Bash", command=["git commit"])))},
               P),
    stamp_case("bash-command-null", {STATE: state(), T: jl(user("go"), asst(tool("Bash", command=None)))}, P),
    stamp_case("bash-command-number", {STATE: state(), T: jl(user("go"), asst(tool("Bash", command=5)))}, P),
    stamp_case("bash-no-command", {STATE: state(), T: jl(user("go"), asst(tool("Bash", description="x")))}, P),
    stamp_case("git-commit", cmd_turn("git commit -m 'x'"), P),
    stamp_case("git-each-verb", cmd_turn("git cherry-pick a", "git am < p"), P),
    stamp_case("git-am-prefix-only", cmd_turn("git amend", "git commitx", "agit push", "git-commit x"), P),
    stamp_case("git-status-read-only", cmd_turn("git status && git log --oneline", "git diff"), P),
    stamp_case("git-unit-separator", cmd_turn("git\x1fcommit"), P),
    stamp_case("git-ideographic-space", cmd_turn("git　push"), P),
    stamp_case("git-before-unicode-letter", cmd_turn("git pushé"), P),
    stamp_case("gh-pr-create", cmd_turn("gh pr create --fill"), P),
    stamp_case("gh-read-only", cmd_turn("gh pr view 1", "gh issue list", "gh run watch"), P),
    stamp_case("gh-run-rerun", cmd_turn("gh  run\trerun 5"), P),
    stamp_case("cargo-publish", cmd_turn("cargo publish -p x"), P),
    stamp_case("cargo-publishing", cmd_turn("cargo publishing"), P),
    stamp_case("tmux-send-keys", cmd_turn("tmux send-keys -t x"), P),
    stamp_case("rm-at-start", cmd_turn("rm -rf x"), P),
    stamp_case("rm-after-semicolon", cmd_turn("ls;  mv a b"), P),
    stamp_case("rm-after-pipe-tab", cmd_turn("echo|rm\tx"), P),
    stamp_case("rm-after-and", cmd_turn("make && rm x"), P),
    stamp_case("rm-leading-space", cmd_turn("  rm x"), P),
    stamp_case("rm-no-trailing-space", cmd_turn("ls; rm"), P),
    stamp_case("rmdir-not-rm", cmd_turn("rmdir x", "xrm y", "ls ; rmx"), P),
    stamp_case("rm-in-word", cmd_turn("echo farm x"), P),
]


def write_files(tmp, files):
    for rel, body in files.items():
        path = os.path.join(tmp, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        if isinstance(body, dict) and body.get("dir"):
            os.makedirs(path, exist_ok=True)
            continue
        data = bytes.fromhex(body["hex"]) if isinstance(body, dict) else body.encode("utf-8")
        with open(path, "wb") as f:
            f.write(data)


def listing(tmp):
    d = os.path.join(tmp, DATG)
    out = {}
    if os.path.isdir(d):
        for n in sorted(os.listdir(d)):
            p = os.path.join(d, n)
            if os.path.isdir(p):
                out[n] = {"dir": sorted(os.listdir(p))}
            else:
                with open(p, "rb") as f:
                    out[n] = f.read().decode("utf-8", "replace")
    return out


def err(e):
    mod, name = type(e).__module__, type(e).__qualname__
    return (name if mod in ("builtins", "__main__") else f"{mod}.{name}") + f": {e}"


def call(f):
    try:
        return {"ok": f()}
    except Exception as e:
        return {"error": err(e)}


def call_text(f):
    """`call`, with the value as compact `json.dumps` text: a NaN survives, and key order is kept."""
    r = call(f)
    if "ok" in r:
        r["ok"] = json.dumps(r["ok"], ensure_ascii=False, separators=(",", ":"))
    return r


def untmp(value, tmp):
    text = json.dumps(value, ensure_ascii=False)
    for t in (os.path.realpath(tmp), tmp):
        text = text.replace(t, "{tmp}")
    assert tmp not in text and os.path.realpath(tmp) not in text
    return json.loads(text)


def in_tmp(root, n, files, session, fn):
    tmp = os.path.join(root, f"c{n:03d}")
    os.makedirs(tmp)
    write_files(tmp, files)
    os.environ.pop("DATG_SESSION", None)
    if session is not None:
        os.environ["DATG_SESSION"] = session
    err_buf = io.StringIO()
    with contextlib.redirect_stderr(err_buf):
        got = fn(tmp)
    os.environ.pop("DATG_SESSION", None)
    return untmp({**got, "stderr": err_buf.getvalue(), "after": listing(tmp)}, tmp)


def main():
    root = tempfile.mkdtemp()
    n = [0]

    def run(files, session, fn):
        n[0] += 1
        return in_tmp(root, n[0], files, session, fn)

    to_epoch = [{"text": t, "result": call(lambda: datg._to_epoch(t))} for t in TO_EPOCH]
    read_json = [{"name": name, "files": files, **run(files, None, lambda tmp: {
        "result": call_text(lambda: datg._read_json(os.path.join(tmp, STAMP)))})} for name, files in READ_JSON]
    stamp_path = [
        {"name": "legacy", "files": {STATE: state()}, "session": None},
        {"name": "per-pm-session", "files": {STATE: state(), DATG + "/pm-a/state.json": state()},
         "session": "pm-a"},
    ]
    for c in stamp_path:
        c.update(run(c["files"], c["session"], lambda tmp: {
            "result": call(lambda: datg._stamp_path(os.path.join(tmp, "proj")))}))
    turn_tools = [{"name": name, "files": files, "tail_bytes": tail, **run(files, None, lambda tmp: {
        "result": call_text(lambda: datg.turn_tools(os.path.join(tmp, T), tail))})} for name, files, tail in TURN_TOOLS]
    hook_warning = []
    for name, files, session, msg in HOOK_WARNING:
        CLOCK[0] = NOW
        hook_warning.append({"name": name, "files": files, "session": session, "msg": msg, **run(
            files, session, lambda tmp: {"result": call(lambda: datg.log_hook_warning(
                os.path.join(tmp, "proj"), msg))})})
    stamp_turn = []
    for name, files, payload, now, session in STAMP_TURN:
        CLOCK[0] = now

        def go(tmp, payload=payload, now=now):
            p = json.loads(json.dumps(payload).replace("{tmp}", tmp))
            return {"result": call_text(lambda: datg.stamp_turn(os.path.join(tmp, "proj"), p, now))}
        stamp_turn.append({"name": name, "files": files, "payload": payload, "now": now, "session": session,
                           **run(files, session, go)})
    src = freeze_source.source(CHECKOUT, FREEZE, ["datg.py"], SRC)
    out = {"source": src, "recorded_with": {"python": sys.version.split()[0]}, "now": NOW,
           "to_epoch": to_epoch, "read_json": read_json, "stamp_path": stamp_path, "turn_tools": turn_tools,
           "log_hook_warning": hook_warning, "stamp_turn": stamp_turn}
    assert root not in json.dumps(out, ensure_ascii=False)
    json.dump(out, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(root)
    shutil.rmtree(os.path.dirname(SRC))


main()
