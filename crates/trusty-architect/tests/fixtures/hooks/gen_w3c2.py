"""Records the W3c-2 hook goldens for tests/hooks_w3c2_parity.rs (#12291 W3c-2).

Run: python3 -I gen_w3c2.py <architect checkout> <sha> > golden_w3c2.json
Exports scripts/ at <sha> (freeze_source.py) and runs ilio-stop.py's main() and the functions of
pending_hook_dedupe.py in process on synthetic worlds under one temp dir written as <W>. ilio.apply_block and the
sibling modules build_output reads (owner_answers, user_state, pm_cursor, aliases, instructions_intake, il_remind,
datg, stalled_tasks, model_cases), and questions_rc for `decide`, are replaced by fakes each case describes, so
nothing live is read or written.
time.time / time.gmtime read a fixed clock (NOW). Every id and text is made up; no owner name is written.
"""
import builtins
import contextlib
import importlib.util
import io
import json
import os
import shutil
import sys
import tempfile
import time
import types

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, SHA = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, SHA)
sys.path.insert(0, SRC)
NOW = 1790000000.5
_gmtime = time.gmtime
time.time = lambda: NOW
time.gmtime = lambda s=None: _gmtime(NOW if s is None else s)
for k in ("ILIO_PROJECT", "ILIO_DIR", "ILIO_MODE", "ILIO_MAX_REJECTS", "ILIO_SESSION", "DATG_STATE_DIR",
          "DATG_SESSION", "TMUX_PANE", "CLAUDE_CODE_SESSION_ATTENDED"):
    os.environ.pop(k, None)

_spec = importlib.util.spec_from_file_location("ilio_stop", os.path.join(SRC, "ilio-stop.py"))
STOP = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(STOP)
import ilio  # noqa: E402
import pending_hook_dedupe as PHD  # noqa: E402
import technical_level  # noqa: E402

W = tempfile.mkdtemp()

STATE = {"code": "aq", "v": 3, "next": {"G": 2, "D": 1, "A": 1, "T": 3}, "config": {},
         "goals": [{"id": "aq-G01", "rank": 1, "title": "Port the hooks", "finish": "", "status": "active",
                    "maps": ""}],
         "items": [],
         "tasks": [{"id": "aq-T01", "goal": "aq-G01", "title": "Port the stop hook", "status": "running",
                    "pct": 10, "est": "", "remaining": "", "progress_note": "", "created": "2026-11-30T10:00Z"},
                   {"id": "aq-T02", "goal": "aq-G01", "title": "Port the dedupe", "status": "open",
                    "pct": 0, "est": "", "remaining": "", "progress_note": "", "created": "2026-11-30T10:00Z"}],
         "session": {}}


def asst(text):
    return json.dumps({"type": "assistant", "message": {"role": "assistant",
                                                        "content": [{"type": "text", "text": text}]}})


def user(text, **kw):
    return json.dumps(dict({"type": "user", "message": {"role": "user", "content": text}}, **kw))


VALID = "Ported.\n```il\ntask: aq-T01\ndone: ported the reader\npct: 20\nnext: port the counter\n```"
ORDER = "x\n```il\ntask: aq-T01\npct: 20\ndone: ported\nnext: more\n```"
MISSING = "x\n```il\ntask: aq-T01\ndone: ported\n```"
BADFIELD = "x\n```il\ntask: aq-T01\ndone: ported\npct: 20\nnext: more\nbogus: 1\n```"
PROSE = "All done, here is the summary."
POLL = "[poll 10:00Z] wake"
FOOTER = "Dashboard: [local](http://127.0.0.1:7890/) — 1 decisions, 0 blockers"


def long_block(n, done=None):
    """#12502: a valid block whose `next:` line is `n` characters long (and its `done:` line `done` long, when given)."""
    d = "done: " + ("d" * (done - 6) if done else "ported the reader")
    return f"Ported.\n```il\ntask: aq-T01\n{d}\npct: 20\nnext: {'n' * (n - 6)}\n```"


QUEUED = json.dumps({"type": "attachment", "attachment": {"type": "queued_command", "prompt": "[relay from pm] hi"}})


def stop_case(name, lines, stdin=None, env=None, apply="ok", rejects=None, ledger="ok", ilio_dir=True,
              lib=None, metrics=None):
    w = os.path.join(W, "stop-" + name)
    os.makedirs(w)
    if ledger is not None:
        d = os.path.join(w, "il", ".trusty-mpm", "datg")
        os.makedirs(d)
        with open(os.path.join(d, "state.json"), "w", encoding="utf-8") as f:
            f.write(json.dumps(STATE) if ledger == "ok" else ledger)
    idir = os.path.join(w, "ilio")
    if ilio_dir:
        os.makedirs(idir)
        if rejects is not None:
            with open(os.path.join(idir, "stop-rejects.json"), "w", encoding="utf-8") as f:
                f.write(rejects)
        if lib is not None:
            with open(os.path.join(idir, "r-library.json"), "w", encoding="utf-8") as f:
                f.write(lib)
        if metrics is not None:
            with open(os.path.join(idir, "metrics.jsonl"), "w", encoding="utf-8") as f:
                f.write(metrics)
    if lines is not None:
        with open(os.path.join(w, "t.jsonl"), "w", encoding="utf-8") as f:
            f.write("\n".join(lines) + "\n")
    if stdin is None:
        stdin = json.dumps({"transcript_path": os.path.join(w, "t.jsonl"), "session_id": "s1"})
    stdin = stdin.replace("<W>", w)
    full_env = {"ILIO_PROJECT": os.path.join(w, "il"), "ILIO_DIR": idir}
    full_env.update(env or {})
    for k, v in full_env.items():
        os.environ[k] = v
    calls = []

    def fake_apply(text, proj=None):
        calls.append(text)
        if apply != "ok":
            raise RuntimeError(apply)
        return "wrote 1 op(s)"

    ilio.apply_block = fake_apply
    out, err = io.StringIO(), io.StringIO()
    old_in = sys.stdin
    sys.stdin = io.StringIO(stdin)
    try:
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = STOP.main()
    finally:
        sys.stdin = old_in
        for k in full_env:
            os.environ.pop(k, None)
    files = {}
    if os.path.isdir(idir):
        for n in sorted(os.listdir(idir)):
            if n == "r-library.json":
                continue
            with open(os.path.join(idir, n), encoding="utf-8") as f:
                files[n] = f.read()
    rel = lambda s: s.replace(w, "<W>")
    return {"name": name, "stdin": rel(stdin), "transcript": lines, "env": env or {}, "apply": apply,
            "rejects": rejects, "ledger": ledger, "ilio_dir": ilio_dir, "lib": lib, "metrics": metrics,
            "stdout": rel(out.getvalue()), "stderr": rel(err.getvalue()), "exit": code,
            "applied": len(calls), "files": {k: rel(v) for k, v in files.items()}}


def stop_cases():
    U = user("hi")
    c = [
        stop_case("valid-owner", [U, asst(VALID)]),
        stop_case("valid-poll", [user(POLL), asst(VALID)]),
        stop_case("prose-owner", [U, asst(PROSE)]),
        stop_case("prose-poll", [user(POLL), asst(PROSE)]),
        stop_case("prose-queued", [U, asst("a"), QUEUED, asst(PROSE)]),
        stop_case("prose-channel", [user("<channel source=x>hi</channel>"), asst(PROSE)]),
        stop_case("prose-channelx", [user("<channelx>hi"), asst(PROSE)]),
        stop_case("prose-tm", [user("  [TM-relay] x"), asst(PROSE)]),
        stop_case("prose-crosssession-ci", [user("[Cross-Session wake]"), asst(PROSE)]),
        stop_case("order-owner", [U, asst(ORDER)]),
        stop_case("missing-owner", [U, asst(MISSING)]),
        stop_case("badfield-poll", [user(POLL), asst(BADFIELD)]),
        stop_case("poll-warn-mode", [user(POLL), asst(PROSE)], env={"ILIO_MODE": "warn"}),
        stop_case("poll-empty-mode", [user(POLL), asst(PROSE)], env={"ILIO_MODE": ""}),
        stop_case("poll-second-reject", [user(POLL), asst(PROSE)], rejects=json.dumps({"s1:0": 1})),
        stop_case("poll-third-passes", [user(POLL), asst(PROSE)], rejects=json.dumps({"s1:0": 2})),
        stop_case("poll-max-env", [user(POLL), asst(PROSE)], env={"ILIO_MAX_REJECTS": " 3 "},
                  rejects=json.dumps({"s1:0": 2})),
        stop_case("poll-max-zero", [user(POLL), asst(PROSE)], env={"ILIO_MAX_REJECTS": "0"}),
        stop_case("poll-max-bad", [user(POLL), asst(PROSE)], env={"ILIO_MAX_REJECTS": "two"}),
        stop_case("poll-rejects-trim", [user(POLL), asst(PROSE)],
                  rejects=json.dumps({f"k{i}": 1 for i in range(55)})),
        stop_case("poll-rejects-corrupt", [user(POLL), asst(PROSE)], rejects="{nope"),
        stop_case("poll-rejects-list", [user(POLL), asst(PROSE)], rejects="[1]"),
        stop_case("poll-rejects-str-count", [user(POLL), asst(PROSE)], rejects=json.dumps({"s1:0": "1"})),
        stop_case("poll-no-ilio-dir-pass", [user(POLL), asst(PROSE)], ilio_dir=False,
                  env={"ILIO_MAX_REJECTS": "0"}),
        stop_case("apply-fails", [U, asst(VALID)], apply="ledger locked"),
        stop_case("order-apply-fails", [U, asst(ORDER)], apply="boom"),
        stop_case("subagent", [user(POLL), asst(PROSE)],
                  stdin=json.dumps({"transcript_path": "<W>/t.jsonl", "agent_id": "a1"})),
        stop_case("headless", [user(POLL), asst(PROSE)], env={"CLAUDE_CODE_SESSION_ATTENDED": "0"}),
        stop_case("no-session-id", [user(POLL), asst(PROSE)],
                  stdin=json.dumps({"transcript_path": "<W>/t.jsonl"})),
        stop_case("int-session-id", [user(POLL), asst(PROSE)],
                  stdin=json.dumps({"transcript_path": "<W>/t.jsonl", "session_id": 7})),
        stop_case("tool-only", [user(POLL), json.dumps({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "x"}]}})]),
        stop_case("string-content", [user(POLL), json.dumps({"type": "assistant", "message": {"content": VALID}})]),
        stop_case("skips-bad-json", [user(POLL), "not json", asst(PROSE), ""]),
        stop_case("list-line-raises", [user(POLL), asst(PROSE), "[1]"]),
        stop_case("content-int-raises", [user(POLL), json.dumps({"type": "assistant", "message": {"content": 5}})]),
        stop_case("content-zero", [user(POLL), json.dumps({"type": "assistant", "message": {"content": 0}})]),
        stop_case("text-int-raises", [user(POLL), json.dumps({"type": "assistant", "message": {"content": [
            {"type": "text", "text": 5}]}})]),
        stop_case("tool-result-skipped", [user(POLL), asst("a"), json.dumps({"type": "user", "message": {
            "content": [{"type": "tool_result", "content": "x"}]}}), asst(PROSE)]),
        stop_case("meta-skipped", [U, asst("a"), user(POLL, isMeta=True), asst(PROSE)]),
        stop_case("list-prompt", [json.dumps({"type": "user", "message": {"content": [
            {"type": "text", "text": "[poll"}, {"type": "text", "text": "x"}]}}), asst(PROSE)]),
        stop_case("prompt-message-list-raises", [json.dumps({"type": "user", "message": ["x"]}), asst(PROSE)]),
        stop_case("prompt-text-int-raises", [json.dumps({"type": "user", "message": {"content": [
            {"type": "text", "text": 1}]}}), asst(PROSE)]),
        stop_case("blank-prompt-kept-last", [user(POLL), asst("a"), user("   "), asst(PROSE)]),
        stop_case("ledger-missing", [user(POLL), asst(PROSE)], ledger=None),
        stop_case("ledger-bad-shape", [user(POLL), asst(PROSE)], ledger=json.dumps({"code": "aq"})),
        stop_case("stdin-not-json", None, stdin="{nope"),
        stop_case("stdin-list", None, stdin="[1]"),
        stop_case("no-transcript", None, stdin=json.dumps({"transcript_path": "<W>/none.jsonl"})),
        stop_case("ilio-session-env", [U, asst(VALID)], env={"ILIO_SESSION": "tm-other"}),
        stop_case("unicode-len", [U, asst("café ✓ " + VALID)]),
        stop_case("free-done", [U, asst(VALID.replace("done: ported the reader", "done: free: idle"))]),
        # #12502: a 241-400 character line is accepted with a `warn` metrics row; over 400 it is refused.
        stop_case("long-241-owner", [U, asst(long_block(241))]),
        stop_case("long-300-poll", [user(POLL), asst(long_block(300))]),
        stop_case("long-400-owner", [U, asst(long_block(400))]),
        stop_case("long-240-owner", [U, asst(long_block(240))]),
        stop_case("long-401-owner", [U, asst(long_block(401))]),
        stop_case("long-401-poll", [user(POLL), asst(long_block(401))]),
        stop_case("long-two-warns", [U, asst(long_block(300, done=260))]),
        stop_case("long-warn-mode", [user(POLL), asst(long_block(500))], env={"ILIO_MODE": "warn"}),
        # #12502: a poll-prompted reply that carries the dashboard footer is owner-facing (baseline 57cb71a473).
        stop_case("prose-poll-footer", [user(POLL), asst(PROSE + "\n" + FOOTER)]),
        # #12294 (d6e298de5f): one warn row per block; a block another verb already warned logs none.
        stop_case("long-warned-before", [user(POLL), asst(long_block(300))], metrics=warned(long_block(300))),
        stop_case("long-warned-other-block", [user(POLL), asst(long_block(300))],
                  metrics=warned(long_block(301))),
    ]
    return c


def warned(text):
    """#12294: a `warn` row another verb wrote for block `text` (its key from the frozen ilio._block_key)."""
    return json.dumps({"event": "warn", "verb": "check", "block": ilio._block_key(ilio.parse_block(text))}) + "\n"


# ---- pending_hook_dedupe ------------------------------------------------------------------------------------

def _run(fn):
    try:
        return {"ret": fn()}
    except Exception as e:  # noqa: BLE001
        return {"raises": type(e).__name__}


def _state_case(name, state, fn):
    p = os.path.join(W, "st-" + name + ".json")
    if state is not None:
        with open(p, "w", encoding="utf-8") as f:
            f.write(state if isinstance(state, str) else json.dumps(state))
    r = _run(lambda: fn(p))
    after = None
    if os.path.exists(p):
        with open(p, encoding="utf-8") as f:
            after = f.read()
    r.update({"name": name, "state": state if isinstance(state, (str, type(None))) else json.dumps(state),
              "after": after})
    return r


IT = [{"id": "D2", "kind": "answer", "at": 5.0, "text": "pick fast", "qid": "dash:D2"},
      {"id": "D1", "kind": "interactive", "at": 3.0, "text": "x" * 70},
      {"id": "N1", "kind": "nudge", "at": 1.0, "text": "move it", "session": "pm-a"},
      {"id": "N2", "kind": "nudge", "at": 1.0, "text": "move it too", "session": ""},
      {"id": "S1", "kind": "status_request", "at": 2.0, "text": "how is it", "via": "status_requested_at"},
      {"id": "S2", "kind": "status_request", "at": 2.0, "text": "plain", "via": "other"},
      {"id": "T9", "kind": "architect_do", "at": 4.0, "text": "do the thing", "qid": "aq:T9", "task": "aq-T01"},
      {"id": "T8", "kind": "architect_do", "at": 4.0, "text": "t", "title": "a titled do"},
      {"id": "K1", "kind": "ask", "at": 6.0, "text": "add a page", "filed_as": "#12", "type": "issue",
       "dash": "D9"},
      {"id": "K2", "kind": "ask", "at": 6.0, "text": "no type", "filed_as": "#13"},
      {"id": "U1", "kind": "owner_unpark_due", "at": 7.0, "text": "dropped"}]


def _cases(fn, specs):
    out = []
    for name, state, args in specs:
        r = _state_case(name, state, lambda p, a=args: fn(p, a))
        r["args"] = args
        out.append(r)
    return out


# #12294 (46b4c60a96): `decide` drops an interactive item already in the questions queue while the questions
# session runs. `questions_rc` is a fake each case describes (`q`): no `q` is a session that is down, `up` and
# `queue` answer `tmux_up` and `read_queue`, `raise` makes `tmux_up` raise. Nothing live is read.
def _questions(q):
    q = q or {"up": False, "queue": []}

    def tmux_up(session):
        return _maybe_raise(q)["up"]

    sys.modules["questions_rc"] = types.SimpleNamespace(SESSION="tm-architect-questions", tmux_up=tmux_up,
                                                        read_queue=lambda: list(q["queue"]))


def _decide(p, x):
    _questions(x.get("q"))
    return PHD.decide(x["items"], p, x["session"], NOW, x["us"], x["reason"])


def dedupe_cases():
    one = [IT[0]]
    fp1 = json.dumps(sorted((i["id"], i["kind"], i["at"]) for i in one))
    many = {f"s{i}": {"fp": "x", "last": float(i)} for i in range(20)}
    a = lambda items, session="s1", us=None, reason=None, q=None: dict(
        {"items": items, "session": session, "us": us, "reason": reason}, **({"q": q} if q else {}))
    up = lambda *ids: {"up": True, "queue": list(ids)}
    return _cases(_decide, [
        ("interactive-queued-up", None, a([IT[0], IT[1]], q=up("D1", "Z9"))),
        ("interactive-queued-down", None, a([IT[0], IT[1]], q={"up": False, "queue": ["D1"]})),
        ("interactive-not-queued", None, a([IT[0], IT[1]], q=up("D2"))),
        ("interactive-only-queued", {"s1": {"fp": fp1, "last": NOW - 5}}, a([IT[1]], q=up("D1"))),
        ("interactive-tmux-raises", None, a([IT[1]], q={"raise": ["OSError", "no tmux"]})),
        ("interactive-no-id-raises", None, a([{"kind": "interactive", "at": 1.0, "text": "t"}], q=up())),
        ("interactive-int-id", None, a([{"id": 7, "kind": "interactive", "at": 1.0, "text": "t"}], q=up("7"))),
        ("all-kinds", None, a(IT, us="active", reason="owner signal")),
        ("state-no-reason", None, a([], us="away")),
        ("nothing", None, a([])),
        ("only-unpark", None, a([IT[-1]])),
        ("repeat-within", {"s1": {"fp": fp1, "last": NOW - 100}}, a(one)),
        ("repeat-after", {"s1": {"fp": fp1, "last": NOW - 900}}, a(one)),
        ("repeat-str-last", {"s1": {"fp": fp1, "last": str(NOW - 5)}}, a(one)),
        ("repeat-bad-last", {"s1": {"fp": fp1, "last": "soon"}}, a(one)),
        ("state-repeat", {"s1": {"us": "active", "us_last": NOW - 10}}, a([], us="active", reason="r")),
        ("state-change", {"s1": {"us": "away", "us_last": NOW - 10}}, a([], us="active", reason="r")),
        ("fp-cleared", {"s1": {"fp": fp1, "last": 1.0}}, a([])),
        ("unchanged-no-write", {"s1": {"fp": "", "last": 1.0}}, a([])),
        ("evict", many, a(one, session="new")),
        ("corrupt-state", "{nope", a(one)),
        ("list-state", "[1, 2]", a(one)),
        ("prev-list-raises", {"s1": [1]}, a(one)),
        ("missing-id-raises", None, a([{"kind": "x", "at": 1}])),
        ("mixed-at-raises", None, a([{"id": "a", "kind": "k", "at": 1}, {"id": "a", "kind": "k", "at": "z"}])),
        ("int-at", None, a([{"id": "a", "kind": "k", "at": 2, "text": "t"},
                            {"id": "a", "kind": "k", "at": 1.5, "text": "u"}])),
        ("unicode-text", None, a([{"id": "a", "kind": "k", "at": 1, "text": "é" * 65 + "✓"}])),
    ])


def level_cases():
    return _cases(lambda p, x: PHD.level_line(p, "s1", x["level"], NOW), [
        ("level-first", None, {"level": "engineer"}),
        ("level-unknown", None, {"level": "wizard"}),
        ("level-repeat", {"s1": {"fp": "x", "tl": "cto", "tl_last": NOW - 5}}, {"level": "cto"}),
        ("level-after", {"s1": {"tl": "cto", "tl_last": NOW - 901, "us": "a"}}, {"level": "cto"}),
        ("level-change", {"s1": {"tl": "pm", "tl_last": NOW - 5}}, {"level": "cto"}),
    ])


def unread_cases():
    b = lambda block, prompt=False: {"text": block, "force": prompt}
    return _cases(lambda p, x: PHD.unread_block(x["text"], "s1", x["force"], NOW, p), [
        ("unread-first", None, b("MSG 1")),
        ("unread-same", {"unread:s1": {"fp": "MSG 1", "last": NOW - 5}}, b("MSG 1")),
        ("unread-same-prompt", {"unread:s1": {"fp": "MSG 1", "last": NOW - 5}}, b("MSG 1", True)),
        ("unread-same-prompt-list", {"unread:s1": [1]}, b("MSG 1", True)),
        ("unread-changed", {"unread:s1": {"fp": "MSG 0", "last": NOW - 5}}, b("MSG 1")),
        ("unread-empty-clears", {"unread:s1": {"fp": "MSG 0", "last": 1.0}, "s1": {}}, b("")),
        ("unread-empty-none", None, b(None)),
        ("unread-bad-last", {"unread:s1": {"fp": "MSG 1", "last": "x"}}, b("MSG 1")),
    ])


def _intake(p, x):
    sys.modules["instructions_intake"] = types.SimpleNamespace(line=lambda ctx: x["text"])
    return PHD.intake_line("s1", NOW, p, ctx=object())


def intake_cases():
    t = lambda text: {"text": text, "force": False}
    return _cases(_intake, [
        ("intake-first", None, t("UNFILED: 2")),
        ("intake-same", {"intake:s1": {"fp": "UNFILED: 2", "last": NOW - 5}}, t("UNFILED: 2")),
        ("intake-old", {"intake:s1": {"fp": "UNFILED: 2", "last": NOW - 900}}, t("UNFILED: 2")),
        ("intake-clear", {"intake:s1": {"fp": "UNFILED: 2", "last": 1.0}}, t("")),
        ("intake-none", None, t(None)),
    ])


def owner_cases():
    prompts = ["hello", "  hello", "", "   ", "[poll 1]", "[Poll x", " [heartbeat", "[handback", "[relay",
               "[mcp", "[cross-session", "[tm-x", "<channel a>", "<channelx>", "<cross-session x", "<task>",
               "/clear", "Resume from the Architect IL: go", "[daily goal reconcile] x", "[Ann chat main 1] hi",
               "ſx", "[croſſ-session", "[handbacK", "[heartbeat"]
    out = [{"d": {"hook_event_name": "UserPromptSubmit", "prompt": p}, "ret": PHD.owner_prompt(
        {"hook_event_name": "UserPromptSubmit", "prompt": p})} for p in prompts]
    for d in [{"hook_event_name": "PostToolUse", "prompt": "hi"}, {"prompt": "hi"},
              {"hook_event_name": "UserPromptSubmit", "prompt": None},
              {"hook_event_name": "UserPromptSubmit", "prompt": 5},
              {"hook_event_name": "UserPromptSubmit"}]:
        out.append({"d": d, "ret": PHD.owner_prompt(d)})
    return out


# ---- build_output with fakes ---------------------------------------------------------------------------------

def _maybe_raise(v):
    if isinstance(v, dict) and "raise" in v:
        kind, msg = v["raise"]
        raise getattr(builtins, kind)(msg)
    return v


def install_fakes(src, log):
    def mod(name, **fns):
        m = types.ModuleType(name)
        for k, f in fns.items():
            setattr(m, k, f)
        sys.modules[name] = m

    def record_signal(qroot, why, now):
        log.append(["record_signal", why])
        _maybe_raise(src.get("record_signal"))

    def sync_signal(qroot, now):
        log.append(["sync_signal"])
        _maybe_raise(src.get("sync_signal"))

    mod("owner_answers", pending=lambda q: _maybe_raise(src.get("pending", [])), qualified=lambda q, items: items)
    mod("user_state", record_signal=record_signal, sync_signal=sync_signal,
        effective=lambda q, now: _maybe_raise(src.get("effective", {"state": "", "reason": ""})))
    technical_level.read = lambda q: _maybe_raise(src.get("level", "pm"))
    mod("pm_cursor", inject_block=lambda now=None: _maybe_raise(src.get("inject", "")))
    mod("aliases", resolve_line=lambda p: _maybe_raise(src.get("names")))
    mod("instructions", Ctx=lambda: object())
    mod("instructions_intake", line=lambda ctx: _maybe_raise(src.get("intake", "")))
    rem = src.get("remind", {"exists": False})
    rfile = os.path.join(W, "remind-state.json")
    if os.path.exists(rfile):
        os.remove(rfile)
    if isinstance(rem, dict) and rem.get("exists"):
        with open(rfile, "w") as f:
            f.write("{}")

    def ack(project, prompt, clock):
        log.append(["ack", prompt])
        return _maybe_raise(rem.get("ack", [[], []]))

    def footer_line(rows):
        return _maybe_raise(rem.get("footer"))

    mod("il_remind", il_dir=lambda: W, ack=ack, unacked=lambda st, clock: _maybe_raise(rem.get("rows", [])),
        footer_line=footer_line)

    def load_state(path):
        if path.endswith(os.path.join("local", "il")):
            return _maybe_raise(src.get("stalled_state", {}))
        return {}

    mod("datg", paths=lambda project: (W, rfile, ""), load_state=load_state)
    mod("stalled_tasks", line=lambda st: _maybe_raise(src.get("stalled")),
        unasked_line=lambda st: _maybe_raise(src.get("unasked")))
    mod("model_cases", tick=lambda now: _maybe_raise(src.get("tick")))


def build_case(name, d, src, state=None):
    p = os.path.join(W, "bo-" + name + ".json")
    if state is not None:
        with open(p, "w", encoding="utf-8") as f:
            f.write(json.dumps(state))
    PHD.STATE = p
    log = []
    install_fakes(src, log)
    err = io.StringIO()
    r = {"name": name, "d": d, "src": src, "state": json.dumps(state) if state is not None else None}
    try:
        with contextlib.redirect_stderr(err):
            out = PHD.build_output(d, NOW)
        r["stdout"] = json.dumps(out) if out else ""
    except Exception as e:  # noqa: BLE001
        r["raises"] = type(e).__name__
        r["stdout"] = ""
    r["stderr"] = err.getvalue()
    r["calls"] = log
    with contextlib.suppress(OSError), open(p, encoding="utf-8") as f:
        r["after"] = f.read()
    return r


def build_cases():
    ups = lambda prompt, **kw: dict({"hook_event_name": "UserPromptSubmit", "session_id": "s1", "prompt": prompt},
                                    **kw)
    ptu = {"hook_event_name": "PostToolUse", "session_id": "s1"}
    items = [IT[0], IT[2]]
    eff = {"state": "active", "reason": "owner turn"}
    rows = {"exists": True, "ack": [["aq-T01#1"], ["aq-T02#9: no such reminder"]],
            "footer": "REMINDERS: aq-T01#2 due 10:00Z", "rows": [1]}
    return [
        build_case("empty", {}, {}),
        build_case("not-dict", [1], {}),
        build_case("subagent", dict(ptu, agent_id="a"), {"pending": items}),
        build_case("ptu-everything", ptu, {"pending": items, "effective": eff, "level": "engineer",
                                           "inject": "PM MESSAGES: 1 unread", "intake": "UNFILED: 1",
                                           "remind": rows, "stalled": "STALLED: x", "unasked": "OWNER WAIT: y"}),
        build_case("ups-owner-everything", ups("ack aq-T01#1 "), {
            "pending": items, "effective": eff, "level": "cto", "inject": "PM MESSAGES: 1 unread",
            "names": "NAMES: pm-a = alpha", "intake": "UNFILED: 1", "remind": rows, "stalled": "STALLED: x",
            "unasked": "OWNER WAIT: y"}),
        build_case("ups-poll", ups("[poll 1]"), {"names": "NAMES: never", "remind": rows, "stalled": "S"}),
        build_case("throttled-ptu", ptu, {"pending": items, "effective": eff, "level": "pm",
                                          "inject": "M", "intake": "I",
                                          "remind": dict(rows, footer="REMINDERS: same")},
                   state={"s1": {"fp": json.dumps(sorted((i["id"], i["kind"], i["at"]) for i in items)),
                                 "last": NOW - 5, "us": "active", "us_last": NOW - 5, "tl": "pm",
                                 "tl_last": NOW - 5},
                          "unread:s1": {"fp": "M", "last": NOW - 5}, "intake:s1": {"fp": "I", "last": NOW - 5},
                          "remind:s1": {"fp": "same", "last": NOW - 5}}),
        build_case("signal-fails", ups("hi"), {"record_signal": {"raise": ["ValueError", "store refused"]},
                                               "effective": eff}),
        build_case("sync-fails", ptu, {"sync_signal": {"raise": ["PermissionError", "locked"]}, "effective": eff}),
        build_case("pending-oserror", ptu, {"pending": {"raise": ["FileNotFoundError", "no queue"]},
                                            "level": "cto", "inject": "M"}),
        build_case("pending-keyerror", ptu, {"pending": {"raise": ["KeyError", "id"]}, "inject": "M"}),
        build_case("decide-raises", ptu, {"pending": [{"kind": "x", "at": 1}], "inject": "M"}),
        build_case("level-fails", ptu, {"effective": eff, "level": {"raise": ["ValueError", "bad level"]}}),
        build_case("inject-fails", ptu, {"inject": {"raise": ["RuntimeError", "queue gone"]}}),
        build_case("names-fails", ups("hi"), {"names": {"raise": ["KeyError", "x"]}}),
        build_case("intake-fails", ptu, {"intake": {"raise": ["OSError", "no transcripts"]}}),
        build_case("remind-ack-fails", ups("ack x"), {"remind": {"exists": True,
                                                                 "ack": {"raise": ["ValueError", "locked"]}}}),
        build_case("remind-footer-nocolon", ptu, {"remind": {"exists": True, "rows": [1], "footer": "nocolon"}}),
        build_case("remind-cleared", ptu, {"remind": {"exists": True, "rows": []}},
                   state={"remind:s1": {"fp": "old", "last": 1.0}}),
        build_case("remind-no-ledger", ups("ack x"), {"remind": {"exists": False}}),
        build_case("stalled-fails", ups("hi"), {"stalled_state": {"raise": ["OSError", "no ledger"]}}),
        build_case("unasked-fails", ups("hi"), {"stalled": "STALLED: x", "unasked": {"raise": ["TypeError", "t"]}}),
        build_case("tick-fails", ptu, {"tick": {"raise": ["OSError", "spawn"]}, "inject": "M"}),
        build_case("event-missing", {"session_id": "s1"}, {"inject": "M"}),
        build_case("int-session", {"hook_event_name": "PostToolUse", "session_id": 7}, {"inject": "M"}),
    ]


def main():
    stop = stop_cases()
    ded = {"decide": dedupe_cases(), "level": level_cases(), "unread": unread_cases(), "intake": intake_cases(),
           "owner": owner_cases(), "build": build_cases()}
    # The owner's name in the reminders line is read from the frozen script, never written here.
    text = open(os.path.join(SRC, "pending_hook_dedupe.py"), encoding="utf-8").read()
    owner = text.split("the footer carries them until ", 1)[1].split(" acks with", 1)[0]
    rel = lambda o: json.loads(json.dumps(o, ensure_ascii=False).replace(W, "<W>")
                               .replace(f"until {owner} acks", "until <OWNER> acks"))
    src = freeze_source.source(CHECKOUT, SHA, ["ilio-stop.py"], SRC)
    for k in ("owner_answers", "user_state", "pm_cursor", "aliases", "instructions", "instructions_intake",
              "il_remind", "datg", "stalled_tasks", "model_cases", "questions_rc"):
        src["scripts"].pop(k + ".py", None)
    json.dump({"source": src, "now": NOW, "state": STATE, "stop": rel(stop), "dedupe": rel(ded)}, sys.stdout,
              indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(W, ignore_errors=True)


main()
