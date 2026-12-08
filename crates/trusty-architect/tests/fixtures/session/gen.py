"""Records the session goldens for tests/session_parity.rs (#12289).

Usage: python3 -I gen.py <architect checkout> <freeze sha> --bundled <trusty-tools checkout> <commit> > golden.json
       python3 -I gen.py <architect checkout> <freeze sha> control --bundled <trusty-tools checkout> <commit> > golden_control.json
#12433: with --bundled, effort-governor.py is the bundled
python/trusty-architect/scripts copy at <commit>, laid over the freeze export, and
the golden's `bundled_source` records it; every other script stays the freeze's. In `control` mode
the relaunch cases run the bundled session-relaunch.sh, rc-lib.sh and architect_config.py
instead (REL_BUNDLE); input-state.py, self-clear and fleet-restart stay frozen.
The `control` mode (W3a-2) is documented at CONTROL below.
Exports `scripts/` at the freeze commit (`git archive`) and runs the frozen
effort-governor.py, effort-send.sh, turn-active.py and architect-idle.py.

- governor: effort-governor.py's main() in this process, with its
  `datetime` replaced by one whose now() is NOW and PATH set to a stub dir
  (a stub tmux that answers the case's list-sessions, or none at all).
- send: effort-send.sh as a subprocess. A stub tmux holds one pane (screen
  rows, box text, a dim suggestion) and logs its argv; a stub sleep logs its
  argument. input-state.py and effort-governor.py --commit are the frozen
  ones on the real python3. The state's "at" is written as <AT>.
- turn: turn-active.py as a subprocess, the capture on stdin.
- idle: architect-idle.py as a subprocess (HOME is the case root, so its
  transcript dir is under it) and its check(path, now) in this process.
Every session name, account and screen is synthetic. A traceback is
recorded as TRACEBACK plus its last line; paths as ROOT / SCRIPTS.
The golden's `source` records the repo (the checkout's directory name, never
a path), the full freeze sha, and every script that ran with its blob id.
"""
import contextlib
import importlib.util
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timedelta, timezone

ARGS = sys.argv[1:]
TOOLS = BUNDLED = None
if "--bundled" in ARGS:
    i = ARGS.index("--bundled")
    TOOLS, BUNDLED = ARGS[i + 1], ARGS[i + 2]
    del ARGS[i:i + 3]
sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

REPO = ARGS[0]
SHA = subprocess.check_output(["git", "-C", REPO, "rev-parse", ARGS[1] + "^{commit}"], text=True).strip()
LABEL = os.path.basename(subprocess.check_output(["git", "-C", REPO, "rev-parse", "--show-toplevel"], text=True).strip())
EXPORT = os.path.realpath(tempfile.mkdtemp())
subprocess.run(f"git -C '{REPO}' archive {SHA} scripts | tar -x -C '{EXPORT}'", shell=True, check=True)
SCRIPTS = os.path.join(EXPORT, "scripts")
FROM_BUNDLE = ["effort-governor.py"] if BUNDLED and "control" not in ARGS else []
RAN = [n for n in ["effort-governor.py", "effort-send.sh", "turn-active.py", "architect-idle.py",
                   "usage.py", "input-state.py", "fleet-classify.py", "self-ctx.py"] if n not in FROM_BUNDLE]
BSRC = freeze_source.extract_bundled(TOOLS, BUNDLED) if BUNDLED else None
for _n in FROM_BUNDLE:
    shutil.copy2(os.path.join(BSRC, _n), os.path.join(SCRIPTS, _n))
REAL_PATH = os.environ["PATH"]

NOW = datetime(2026, 10, 11, 5, 0, tzinfo=timezone.utc)
R5 = "2026-10-11T07:20:00Z"
RW = "2026-10-17T15:00:00Z"
A1, A2 = "acct-one@example.com", "acct-two@example.com"


def iso(t):
    return t.strftime("%Y-%m-%dT%H:%M:%SZ")


def row(pw=10, p5=10, acct=A1, age_min=2, r5=R5, rw=RW, **extra):
    r = {"ts": iso(NOW - timedelta(minutes=age_min)), "account": acct, "pct5h": p5, "reset5h": r5,
         "pctwk": pw, "resetwk": rw}
    r.update(extra)
    return json.dumps(r)


def norm(text, root):
    if "Traceback" in text:
        last = [l for l in text.splitlines() if l.strip()][-1]
        return "TRACEBACK " + last.replace(root, "ROOT").replace(SCRIPTS, "SCRIPTS")
    return text.replace(SCRIPTS, "SCRIPTS").replace(root, "ROOT")


class Frozen(datetime):
    @classmethod
    def now(cls, tz=None):
        return NOW if tz else NOW.replace(tzinfo=None)


def load(name, f):
    spec = importlib.util.spec_from_file_location(name, os.path.join(SCRIPTS, f))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


STUB_LIST = "#!" + sys.executable + r'''
import json, os, sys
d = os.environ["STUB_DIR"]
with open(os.path.join(d, "calls.jsonl"), "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\n")
sc = json.load(open(os.path.join(d, "scenario.json")))
sys.stdout.write(sc["out"])
sys.exit(sc["exit"])
'''


def stub(root, files):
    b = os.path.join(root, "bin")
    os.makedirs(b, exist_ok=True)
    for name, body in files.items():
        p = os.path.join(b, name)
        open(p, "w").write(body)
        os.chmod(p, 0o755)
    return b


def gcase(name, argv, ledger=(), state=None, tmux=None, env=None):
    """tmux: None (no tmux binary) or {"out": text, "exit": n}."""
    return {"name": name, "argv": argv, "ledger": list(ledger), "state": state, "tmux": tmux, "env": env or {}}


LIVE = {"out": "tm-a\ntm-architect\nother-1\ntm-b\ntm-architect-ilio-poll\n", "exit": 0}
LOW_A = json.dumps({"sessions": {"tm-a": {"level": "low", "at": "2026-10-10T01:00:00Z", "account": A1, "reset": RW}}})
LOW_A_OLD = json.dumps({"sessions": {"tm-a": {"level": "low", "at": "2026-10-10T01:00:00Z", "account": A2, "reset": R5}}})
TWO = json.dumps({"note": "café", "sessions": {"tm-a": {"level": "low"}, "tm-b": {"level": "medium"}}}, indent=1)
AB = ["--sessions", "tm-a,tm-b"]
GOV = [
    gcase("gov_89_normal", AB, [row(89)]),
    gcase("gov_89_9_normal", AB, [row(89.9)]),
    gcase("gov_90_medium", AB, [row(90)]),
    gcase("gov_94_5_medium", AB, [row(94.5)]),
    gcase("gov_95_low", AB, [row(95)]),
    gcase("gov_100_low", AB, [row(100)]),
    gcase("gov_5h_never_drives", AB, [row(10, p5=99)]),
    gcase("gov_newest_row_is_the_account", AB, [row(99, acct=A2, age_min=1), row(10, acct=A1, age_min=30)]),
    gcase("gov_already_low", AB, [row(97)], LOW_A),
    gcase("gov_level_change", AB, [row(91)], LOW_A),
    gcase("gov_restore_window_reset", AB, [row(97, rw="2026-10-11T04:00:00Z")], LOW_A),
    gcase("gov_restore_account_changed", AB, [row(20)], LOW_A_OLD),
    gcase("gov_restore_float_reading", AB, [row(42.5)], LOW_A),
    gcase("gov_restore_no_weekly_figure", AB, [row(None)], LOW_A),
    gcase("gov_stale_reading", AB, [row(99, age_min=25 * 60, r5=None, rw=None)], LOW_A),
    gcase("gov_skip_sessions", ["--sessions", "tm-architect,tm-architect-poll,tm-supervisor-collector,tm-a"], [row(99)]),
    # #12433: the bundled SKIP follows ARCHITECT_SESSION / ARCHITECT_POLL_SESSION (#10571 S1).
    gcase("gov_skip_named_architect", ["--sessions", "tm-architect,tm-boss,tm-boss-poll,tm-supervisor-collector,tm-a"],
          [row(99)], env={"ARCHITECT_SESSION": "tm-boss"}),
    gcase("gov_skip_named_poller", ["--sessions", "tm-architect,tm-architect-poll,tm-p,tm-a"], [row(99)],
          env={"ARCHITECT_POLL_SESSION": "tm-p"}),
    gcase("gov_skip_empty_names", ["--sessions", "tm-architect,tm-architect-poll,tm-architect-ilio,tm-a"], [row(99)],
          env={"ARCHITECT_SESSION": "", "ARCHITECT_POLL_SESSION": ""}),
    gcase("gov_live_named_architect", [], [row(96)], tmux={"out": "tm-a\ntm-boss\ntm-boss-poll\ntm-architect\n", "exit": 0},
          env={"ARCHITECT_SESSION": "tm-boss"}),
    gcase("gov_empty_ledger", AB),
    gcase("gov_invalid_rows_ignored", AB, [row(99, invalid=True), "not json", row(91, age_min=5)]),
    gcase("gov_duplicate_and_empty_sessions", ["--sessions", "tm-b,tm-a,,tm-a"], [row(96)]),
    gcase("gov_live_sessions", [], [row(96)], tmux=LIVE),
    gcase("gov_live_sessions_socket", [], [row(96)], tmux=LIVE, env={"TMUX_SOCKET": "/tmp/session-fixture.sock"}),
    gcase("gov_live_tmux_fails", [], [row(96)], tmux={"out": "tm-a\n", "exit": 1}),
    gcase("gov_live_tmux_missing", [], [row(96)]),
    gcase("gov_state_corrupt", AB, [row(96)], "{not json"),
    gcase("gov_state_not_a_dict", AB, [row(96)], "[1, 2]"),
    gcase("gov_state_sessions_not_a_dict", AB, [row(96)], json.dumps({"sessions": [1]})),
    gcase("gov_commit_low", ["--commit", "tm-a", "low"], [row(96)]),
    gcase("gov_commit_keeps_other_keys", ["--commit", "tm-c", "medium"], [row(92)], TWO),
    gcase("gov_commit_auto_forgets", ["--commit", "tm-a", "auto"], [row(10)], TWO),
    gcase("gov_commit_no_ledger", ["--commit", "tm-a", "low"]),
    gcase("gov_commit_corrupt_state", ["--commit", "tm-a", "low"], [row(96)], "{not json"),
    gcase("gov_commit_bad_level", ["--commit", "tm-a", "high"], [row(96)], TWO),
    gcase("gov_commit_sessions_not_a_dict", ["--commit", "tm-a", "low"], [row(96)], json.dumps({"sessions": "x"})),
    gcase("gov_commit_then_sessions_flag", ["--sessions", "tm-a", "--commit", "tm-a", "low"], [row(96)]),
    gcase("gov_commit_one_arg", ["--commit", "tm-a"], [row(96)]),
    gcase("gov_sessions_no_value", ["--sessions"], [row(96)]),
    gcase("gov_unknown_argument", ["extra"], [row(96)]),
    gcase("gov_abbreviated_option", ["--sess", "tm-a"], [row(96)]),
    gcase("gov_equals_value", ["--sessions=tm-b"], [row(96)]),
]


def run_gov(c):
    root = os.path.realpath(tempfile.mkdtemp())
    st = os.path.join(root, "inbox", "effort-state.json")
    led = os.path.join(root, "ledger.jsonl")
    if c["ledger"]:
        open(led, "w").write("\n".join(c["ledger"]) + "\n")
    if c["state"] is not None:
        os.makedirs(os.path.dirname(st))
        open(st, "w").write(c["state"])
    sd = os.path.join(root, "stub")
    os.makedirs(sd)
    files = {}
    if c["tmux"] is not None:
        json.dump(c["tmux"], open(os.path.join(sd, "scenario.json"), "w"))
        files["tmux"] = STUB_LIST
    b = stub(root, files)
    saved = dict(os.environ)
    os.environ.clear()
    os.environ.update({"PATH": b, "HOME": root, "STUB_DIR": sd, "EFFORT_STATE": st, "USAGE_LEDGER": led, **c["env"]})
    sys.argv = ["effort-governor.py"]
    out, err, code = io.StringIO(), io.StringIO(), 0
    try:
        mod = load("effort_governor", "effort-governor.py")
        mod.datetime = Frozen
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                code = mod.main(c["argv"])
            except SystemExit as e:
                code = e.code
            except Exception:  # noqa: BLE001 - recorded as the script's crash
                import traceback
                traceback.print_exc(file=err)
                code = 1
    finally:
        os.environ.clear()
        os.environ.update(saved)
    calls_path = os.path.join(sd, "calls.jsonl")
    calls = [json.loads(l) for l in open(calls_path)] if os.path.exists(calls_path) else []
    res = dict(c, stdout=norm(out.getvalue(), root), stderr=norm(err.getvalue(), root), code=code,
               calls=calls, state_after=open(st).read() if os.path.exists(st) else None)
    shutil.rmtree(root)
    return res


STUB_PANE = r'''#!/usr/bin/env python3
import json, os, sys
d = os.environ["STUB_DIR"]
with open(os.path.join(d, "calls.jsonl"), "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\n")
p = os.path.join(d, "pane.json")
st = json.load(open(p))
a = sys.argv[1:]
if a[:1] == ["-S"]:
    a = a[2:]
RULE = "─" * 40
if a[0] == "capture-pane":
    if st["capture_fail"]:
        sys.exit(1)
    box = st["input"] + st["hint"] if st["input"] else ("\x1b[2m" + st["suggestion"] + "\x1b[0m" if st["suggestion"] else "")
    rows = st["lines"] + [RULE, "❯ " + box, RULE, "  ? for shortcuts"] if st["box"] else st["lines"]
    text = "\n".join(rows) + "\n"
    if "-e" not in a:
        text = text.replace("\x1b[2m", "").replace("\x1b[0m", "")
    sys.stdout.buffer.write(text.encode().replace(b"<0xff>", b"\xff"))
elif a[0] == "send-keys":
    k = a[3:]
    if k[0] == "-l":
        st["suggestion"] = ""
        if st["echo"] == "drop":
            pass
        elif st["echo"] == "double":
            st["input"] += k[1] * 2
        else:
            st["input"] += k[1]
    elif k[0] == "Enter":
        st["sent"].append(st["input"])
        st["input"] = ""
    json.dump(st, open(p, "w"))
'''
STUB_SLEEP = '''#!/bin/sh
printf '["sleep", "%s"]\\n' "$1" >> "$STUB_DIR/calls.jsonl"
'''


def pane(lines=("Done.",), box=True, text="", suggestion="", hint="", echo="ok", capture_fail=False):
    return {"lines": list(lines), "box": box, "input": text, "suggestion": suggestion, "hint": hint,
            "echo": echo, "capture_fail": capture_fail, "sent": []}


SLEEP0 = {"EFFORT_ECHO_SLEEP": "0"}
SEND_LEDGER = [json.dumps({"ts": "2026-10-11T04:58:00Z", "account": A1, "pctwk": 96, "resetwk": "2099-01-05T15:00:00Z"})]


def scase(name, argv, pn=None, env=None, state=None, ledger=SEND_LEDGER, state_under_file=False):
    return {"name": name, "argv": argv, "pane": pn or pane(), "env": dict(SLEEP0 if env is None else env),
            "state": state, "ledger": list(ledger), "state_under_file": state_under_file}


SEND = [
    scase("send_low_at_idle_prompt", ["tm-a", "low"]),
    scase("send_medium_socket", ["tm-a", "medium"], env={**SLEEP0, "TMUX_SOCKET": "/tmp/session-fixture.sock"}),
    scase("send_auto_forgets", ["tm-a", "auto"], state=LOW_A),
    scase("send_default_echo_sleep", ["tm-a", "low"], env={}),
    scase("send_echo_sleep_half", ["tm-a", "low"], env={"EFFORT_ECHO_SLEEP": "0.5"}),
    scase("send_suggestion_box", ["tm-a", "low"], pane(suggestion="try the tests")),
    scase("send_echo_with_menu_hint", ["tm-a", "low"], pane(hint="  Set the effort level")),
    scase("send_bad_level", ["tm-a", "high"]),
    scase("send_typed_draft", ["tm-a", "low"], pane(text="half-written draft")),
    scase("send_spinner_is_busy", ["tm-a", "low"], pane(lines=["✻ Working… (12s · ↓ 1.2k tokens · esc to interrupt)"])),
    scase("send_turn_running_tokens", ["tm-a", "low"], pane(lines=["✻ Cogitating (3m · 4k tokens)", "Done."])),
    scase("send_turn_running_esc", ["tm-a", "low"], pane(lines=["press esc to interrupt", "Done."])),
    scase("send_tokens_above_last_15", ["tm-a", "low"], pane(lines=["✻ Cogitating (3m · 4k tokens)"] + ["row %d" % i for i in range(12)])),
    scase("send_tokens_inside_last_15", ["tm-a", "low"], pane(lines=["✻ Cogitating (3m · 4k tokens)"] + ["row %d" % i for i in range(10)])),
    scase("send_paren_closed_before_tokens", ["tm-a", "low"], pane(lines=["(done) 4k tokens)", "Done."])),
    scase("send_capture_fails", ["tm-a", "low"], pane(capture_fail=True)),
    scase("send_no_prompt", ["tm-a", "low"], pane(box=False)),
    scase("send_non_utf8_pane", ["tm-a", "low"], pane(lines=["bytes <0xff> here"])),
    scase("send_echo_dropped", ["tm-a", "low"], pane(echo="drop")),
    scase("send_echo_doubled", ["tm-a", "low"], pane(echo="double")),
    scase("send_commit_fails", ["tm-a", "low"], state_under_file=True),
    scase("send_commit_no_ledger", ["tm-a", "medium"], ledger=[]),
    scase("send_missing_args", []),
    scase("send_missing_level", ["tm-a"]),
]


def run_send(c):
    root = os.path.realpath(tempfile.mkdtemp())
    sd = os.path.join(root, "stub")
    os.makedirs(sd)
    json.dump(c["pane"], open(os.path.join(sd, "pane.json"), "w"))
    st = os.path.join(root, "inbox", "effort-state.json")
    if c["state_under_file"]:
        open(os.path.join(root, "afile"), "w").write("x")
        st = os.path.join(root, "afile", "effort-state.json")
    elif c["state"] is not None:
        os.makedirs(os.path.dirname(st))
        open(st, "w").write(c["state"])
    led = os.path.join(root, "ledger.jsonl")
    if c["ledger"]:
        open(led, "w").write("\n".join(c["ledger"]) + "\n")
    b = stub(root, {"tmux": STUB_PANE, "sleep": STUB_SLEEP})
    env = {"PATH": b + ":" + REAL_PATH, "HOME": root, "STUB_DIR": sd, "EFFORT_STATE": st,
           "USAGE_LEDGER": led, "LANG": "en_US.UTF-8", "LC_ALL": "en_US.UTF-8", **c["env"]}
    p = subprocess.run([os.path.join(SCRIPTS, "effort-send.sh"), *c["argv"]], env=env, capture_output=True)
    calls_path = os.path.join(sd, "calls.jsonl")
    calls = [json.loads(l) for l in open(calls_path)] if os.path.exists(calls_path) else []
    after = None
    if os.path.exists(st):
        d = json.load(open(st))
        for v in d.get("sessions", {}).values():
            if "at" in v:
                v["at"] = "<AT>"
        after = d
    sent = json.load(open(os.path.join(sd, "pane.json")))["sent"]
    res = dict(c, stdout=norm(p.stdout.decode(), root), stderr=norm(p.stderr.decode(), root), code=p.returncode,
               calls=calls, state_after=after, sent=sent)
    shutil.rmtree(root)
    return res


RULE = "─" * 40


def screen(above, box="", footer="  ? for shortcuts"):
    return "\n".join(["Earlier output", ""] + above + [RULE, "❯ " + box, RULE, footer]) + "\n"


TURN = [
    ("turn_spinner", screen(["✶ Thinking… (3s · ↓ 10 tokens)"]).encode()),
    ("turn_idle", screen(["✻ Worked for 3s"]).encode()),
    ("turn_esc_to_interrupt", screen(["✶ Thinking… (3s · esc to interrupt)"]).encode()),
    ("turn_background_agents_only", screen(["✻ Worked for 3s"], footer="  ⏵ agent-1 (2m 10s)").encode()),
    ("turn_no_box", b"plain output\n"),
    ("turn_empty_stdin", b""),
    ("turn_non_utf8_stdin", b"bytes \xff here\n"),
]


def run_turn(name, data):
    p = subprocess.run([sys.executable, os.path.join(SCRIPTS, "turn-active.py")], input=data, capture_output=True,
                       env={"PATH": REAL_PATH, "LANG": "en_US.UTF-8", "LC_ALL": "en_US.UTF-8"})
    return {"name": name, "stdin_hex": data.hex(), "stdout": p.stdout.decode(), "stderr": p.stderr.decode(),
            "code": p.returncode}


def a(stop, content):
    return json.dumps({"type": "assistant", "message": {"role": "assistant", "stop_reason": stop, "content": content}})


USER = json.dumps({"type": "user", "message": {"role": "user", "content": "hi"}})
SYS = json.dumps({"type": "system", "content": "x"})
TOOL = [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {}}]
TEXT = [{"type": "text", "text": "done"}]
IDLE_BODY = "\n".join([USER, a("end_turn", TEXT), SYS]) + "\n"
BUSY_BODY = "\n".join([USER, a("tool_use", TOOL)]) + "\n"
CHECKS = [
    ("check_end_turn_is_idle", IDLE_BODY, 60),
    ("check_tool_use_is_busy", BUSY_BODY, 60),
    ("check_fresh_5s", IDLE_BODY, 5),
    ("check_fresh_19_5s", IDLE_BODY, 19.5),
    ("check_fresh_0_5s", IDLE_BODY, 0.5),
    ("check_age_20s_is_old_enough", IDLE_BODY, 20),
    ("check_future_mtime", IDLE_BODY, -3.4),
    ("check_trailing_user_is_busy", "\n".join([a("end_turn", TEXT), USER]) + "\n", 60),
    ("check_tool_use_with_end_turn_is_busy", a("end_turn", TOOL) + "\n", 60),
    ("check_max_tokens_is_busy", a("max_tokens", TEXT) + "\n", 60),
    ("check_no_records_is_unknown", SYS + "\n", 60),
    ("check_message_not_a_dict_skipped", "\n".join([a("end_turn", TEXT), json.dumps({"type": "user", "message": "x"})]) + "\n", 60),
    ("check_role_user_in_assistant_record", json.dumps({"type": "assistant", "message": {"role": "user"}}) + "\n", 60),
    ("check_torn_line_skipped", "\n".join([a("end_turn", TEXT), '{"type": "user", "mess']), 60),
    ("check_crlf_and_blank_lines", "\r\n".join([USER, a("end_turn", TEXT), "", ""]), 60),
    ("check_long_tail_reads_last_64k", "\n".join([USER + " " * 70000, a("end_turn", TEXT)]) + "\n", 60),
    ("check_record_cut_by_64k_window", "\n".join([a("end_turn", TEXT), json.dumps({"type": "system", "pad": "p" * 70000})]) + "\n", 60),
    ("check_content_not_a_list", json.dumps({"type": "assistant", "message": {"role": "assistant", "stop_reason": "end_turn", "content": "plain"}}) + "\n", 60),
    ("check_empty_file", "", 60),
    ("check_non_object_line_crashes", "\n".join([a("end_turn", TEXT), "[1, 2]"]) + "\n", 60),
]


def run_check(name, body, age):
    root = os.path.realpath(tempfile.mkdtemp())
    p = os.path.join(root, "s.jsonl")
    open(p, "w", newline="").write(body)
    mt = 1_790_000_000.0
    os.utime(p, (mt, mt))
    mod = load("architect_idle", "architect-idle.py")
    try:
        code, why = mod.check(p, mt + age)
        err = None
    except Exception as e:  # noqa: BLE001 - recorded as the script's crash
        code, why, err = 1, "", type(e).__name__
    shutil.rmtree(root)
    return {"name": name, "body": body, "age": age, "code": code, "why": why, "crash": err}


OLD = 1_600_000_000.0
CLI = [
    ("cli_idle_path", {"s.jsonl": (IDLE_BODY, OLD)}, ["s.jsonl"], False),
    ("cli_busy_path", {"s.jsonl": (BUSY_BODY, OLD)}, ["s.jsonl"], False),
    ("cli_unknown_path", {"s.jsonl": (SYS + "\n", OLD)}, ["s.jsonl"], False),
    ("cli_missing_path", {}, ["nope.jsonl"], False),
    ("cli_directory_path", {"d.jsonl/": ("", OLD)}, ["d.jsonl"], False),
    ("cli_extra_args_ignored", {"s.jsonl": (IDLE_BODY, OLD)}, ["s.jsonl", "more"], False),
    ("cli_newest_transcript", {"a.jsonl": (BUSY_BODY, OLD), "b.jsonl": (IDLE_BODY, OLD + 10), "c.txt": (BUSY_BODY, OLD + 20)}, [], True),
    ("cli_newest_skips_dirs", {"a.jsonl": (IDLE_BODY, OLD), "z.jsonl/": ("", OLD + 50)}, [], True),
    ("cli_no_transcript", {"notes.txt": ("x", OLD)}, [], True),
    ("cli_no_transcript_dir", {}, [], False),
]


def run_cli(name, files, argv, in_proj):
    root = os.path.realpath(tempfile.mkdtemp())
    proj = os.path.join(root, ".trusty-tools/trusty-mpm/claude-config/projects", EXPORT.replace("/", "-").replace(".", "-"))
    base = proj if in_proj else os.path.join(root, "work")
    if files or in_proj:
        os.makedirs(base)
    for f, (body, mt) in files.items():
        p = os.path.join(base, f.rstrip("/"))
        if f.endswith("/"):
            os.makedirs(p)
        else:
            open(p, "w").write(body)
        os.utime(p, (mt, mt))
    args = [os.path.join(base, x) for x in argv[:1]] + argv[1:]
    p = subprocess.run([sys.executable, os.path.join(SCRIPTS, "architect-idle.py"), *args], capture_output=True,
                       env={"PATH": REAL_PATH, "HOME": root, "LANG": "en_US.UTF-8", "LC_ALL": "en_US.UTF-8"})
    out = {"name": name, "files": {k: [v[0], v[1]] for k, v in files.items()}, "argv": argv, "in_proj": in_proj,
           "stdout": norm(p.stdout.decode(), base),
           "stderr": norm(p.stderr.decode().replace(proj, "PROJ"), base), "code": p.returncode}
    shutil.rmtree(root)
    return out


def blob(name):
    return subprocess.check_output(["git", "-C", REPO, "rev-parse", f"{SHA}:scripts/{name}"], text=True).strip()


# CONTROL (W3a-2): session-relaunch.sh, self-clear.sh and fleet-restart.sh, each run by bash in its own copy of
# the frozen scripts (ROOT), so ROOT/inbox is the case's. Stubs on PATH, every one logging its argv in order to
# calls.jsonl: tmux (STUB_CTRL: panes by session, list-sessions answers, display/display-message reads,
# kill-server), sleep, tm, ps, pgrep; date (a pinned 05:00:00Z) and id (501) log nothing. input-state.py and
# rc-lib.sh are the frozen ones. relaunch_brief.py, datg.py, architect-idle.py and turn-active.py are replaced by a
# stub (STUB_PY) that logs ["py", <name>, *args] and answers from the case. The relay marker's owner name in
# session-relaunch.sh is replaced with "Synth" before the run (#12289: no owner text in a public golden); the
# recorded blob ids are the unpatched freeze blobs.
import re  # noqa: E402 - the control section's only extra import

MODE = ARGS[2] if len(ARGS) > 2 else "effort"
CTRL_RAN = ["session-relaunch.sh", "self-clear.sh", "fleet-restart.sh", "rc-lib.sh", "input-state.py"]
CTRL_STUBBED = ["relaunch_brief.py", "datg.py", "architect-idle.py", "turn-active.py"]
# #12433: the relaunch cases run these from the bundled copy (owner marker, IL-CONFIG, `=$s:` targets).
# input-state.py stays frozen: it is outside #12433's script list, and the bundled copy reads a busy pane
# differently (rel_busy_box); that drift is reported on #12433, not ported here.
REL_BUNDLE = ["session-relaunch.sh", "rc-lib.sh", "architect_config.py"] if BUNDLED else []
OWNER_CFG = "local/architect.json=" + json.dumps({"owner_name": "Synth"})

STUB_CTRL = "#!" + sys.executable + r'''
import json, os, re, sys
d = os.environ["STUB_DIR"]
with open(os.path.join(d, "calls.jsonl"), "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\n")
p = os.path.join(d, "state.json")
st = json.load(open(p))
a = sys.argv[1:]
if a[:1] == ["-S"]:
    a = a[2:]
RULE = "─" * 40
RCDLG = ["Remote Control", "Disconnect this session", "Show QR code"]
def pane(t):
    return st["panes"].get(t[1:].rstrip(":")) if t else None
def target(a):
    return a[a.index("-t") + 1] if "-t" in a else None
def screen(P):
    if P["cmd"] == "zsh":
        rows = P["lines"] + ["user@host ~ % "]
    elif P["dialog"]:
        rows = P["lines"] + ["Background work is running", "  ❯ 1. Exit and stop tasks", "    2. Cancel"]
    else:
        box = P["input"] if P["input"] else ("\x1b[2m" + P["sugg"] + "\x1b[0m" if P["sugg"] else "")
        foot = "  ? for shortcuts" + (" · /rc" if P["rc_on"] else "")
        rows = P["lines"] + [RULE, "❯ " + box, RULE, foot]
    return "\n".join(rows) + "\n"
code = 0
v = a[0]
if v == "list-sessions":
    ans = st["list"][0] if len(st["list"]) == 1 else st["list"].pop(0)
    sys.stdout.write(ans["out"])
    code = ans["exit"]
elif v == "kill-server":
    code = st["kill_exit"]
elif v in ("display", "display-message"):
    fmt = a[-1]
    P = pane(target(a))
    if fmt == "#{socket_path}":
        sys.stdout.write(st["socket_path"])
    elif fmt == "#{pid}":
        sys.stdout.write(st["pid"] + "\n")
    elif P is None:
        code = 1
    elif fmt == "#{pane_current_command}":
        sys.stdout.write(P["cmd"] + "\n")
    elif fmt == "#{pane_pid}":
        sys.stdout.write(P["pane_pid"] + "\n")
elif v == "capture-pane":
    P = pane(target(a))
    if P is None or P["fail"]:
        code = 1
    else:
        text = screen(P)
        if "-e" not in a:
            text = re.sub(r"\x1b\[[0-9;]*m", "", text)
        sys.stdout.write(text)
elif v == "send-keys":
    P = pane(target(a))
    k = a[a.index("-t") + 2:]
    if P is None:
        code = 1
    elif k[0] == "-l":
        if any(k[1].startswith(x) for x in P["mangle"]):
            P["input"] += "X" + k[1]
            P["sugg"] = ""
        elif not any(k[1].startswith(x) for x in P["drop"]):
            P["input"] += k[1]
            P["sugg"] = ""
    elif k[0] == "C-u":
        if not P["cu_ignored"]:
            P["input"] = ""
    elif k[0] == "Escape":
        P["lines"] = [l for l in P["lines"] if l not in RCDLG]
    elif k[0] == "Enter":
        if P["dialog"]:
            P["dialog"], P["cmd"], P["lines"] = False, "zsh", ["Stopped."]
        else:
            line, P["input"] = P["input"], ""
            P["sent"].append(line)
            if line == "/exit":
                if P["on_exit"] == "zsh":
                    P["cmd"], P["lines"] = "zsh", ["Bye."]
                elif P["on_exit"] == "dialog":
                    P["dialog"] = True
            elif line == "tm" and P["cmd"] == "zsh":
                if P["on_tm"] == "claude":
                    P["cmd"], P["lines"] = "claude", ["Claude Code v9", "Restored."]
                else:
                    P["lines"] = P["lines"] + ["tm: starting"]
            elif line == "/clear":
                P["lines"] = ["(no content)"]
            elif line.startswith("/remote-control"):
                if P["rc"] == "url":
                    P["lines"] = P["lines"] + ["Remote Control: https://claude.ai/code/session_NEW01"]
                    P["rc_on"] = True
                elif P["rc"] == "dialog":
                    P["lines"] = P["lines"] + RCDLG
json.dump(st, open(p, "w"))
sys.exit(code)
'''

STUB_PY = "#!" + sys.executable + r'''
import json, os, sys
d = os.environ["STUB_DIR"]
name = os.path.basename(sys.argv[0])
args = sys.argv[1:]
with open(os.path.join(d, "calls.jsonl"), "a") as f:
    f.write(json.dumps(["py", name, *args]) + "\n")
p = os.path.join(d, "state.json")
st = json.load(open(p))
def pop(key):
    seq = st[key]
    v = seq[0] if len(seq) == 1 else seq.pop(0)
    json.dump(st, open(p, "w"))
    return v
if name == "relaunch_brief.py":
    if args[0] == "sync":
        sys.exit(st["sync"])
    mode = st["render"]
    if mode == "echo":
        sys.stdout.write("Resume via " + " ".join(args[1:]))
    elif mode == "long":
        sys.stdout.write(" ".join("step%03d" % i for i in range(90)))
    sys.exit(0)
if name == "datg.py":
    if args[-1] == "fresh":
        sys.exit(st["fresh"])
    sys.stdout.write(st["digest"][1])
    sys.exit(st["digest"][0])
if name == "architect-idle.py":
    sys.exit(pop("idle"))
if name == "turn-active.py":
    sys.stdin.read()
    sys.exit(pop("turn"))
'''

STUB_SH = {
    "sleep": "#!/bin/sh\nprintf '[\"sleep\", \"%s\"]\\n' \"$1\" >> \"$STUB_DIR/calls.jsonl\"\n",
    "date": "#!/bin/sh\nfor a; do f=$a; done\ncase \"$f\" in '+%H:%M:%SZ') echo 05:00:00Z ;; '+%H:%MZ') echo 05:00Z ;; *) echo 2026 ;; esac\n",
    "id": "#!/bin/sh\necho 501\n",
    "tm": "#!" + sys.executable + "\nimport json, os, sys\nd = os.environ['STUB_DIR']\n"
          "open(os.path.join(d, 'calls.jsonl'), 'a').write(json.dumps(['tm', *sys.argv[1:]]) + '\\n')\n"
          "st = json.load(open(os.path.join(d, 'state.json')))\n"
          "sys.stdout.write(st['tm_out'].replace('{s}', sys.argv[-1]))\n",
    "ps": "#!/bin/sh\nprintf '[\"ps\", \"%s\", \"%s\", \"%s\", \"%s\"]\\n' \"$1\" \"$2\" \"$3\" \"$4\" >> \"$STUB_DIR/calls.jsonl\"\n"
          "[ -n \"$4\" ] || exit 1\necho '  31'\n",
    "pgrep": "#!/bin/sh\nprintf '[\"pgrep\", \"%s\", \"%s\"]\\n' \"$1\" \"$2\" >> \"$STUB_DIR/calls.jsonl\"\nprintf '4242\\n4243\\n'\n",
}


def cpane(cmd="claude", lines=("Done.",), text="", sugg="", drop=(), mangle=(), on_exit="zsh", on_tm="claude",
          rc="none", rc_on=False, fail=False, cu_ignored=False, pane_pid="5151"):
    return {"cmd": cmd, "lines": list(lines), "input": text, "sugg": sugg, "drop": list(drop), "mangle": list(mangle),
            "on_exit": on_exit,
            "on_tm": on_tm, "rc": rc, "rc_on": rc_on, "dialog": False, "fail": fail, "cu_ignored": cu_ignored,
            "pane_pid": pane_pid, "sent": []}


def ccase(name, script, argv, panes, env=None, files=(), **st):
    """files: paths under ROOT to create (a trailing / makes a directory); "<LIVE>"/"<DEAD>" contents are pids."""
    state = {"panes": panes, "list": [{"out": "", "exit": 1}], "socket_path": "", "pid": "4242", "kill_exit": 0,
             "tm_out": "resumed {s}\n", "sync": 0, "render": "echo", "fresh": 0,
             "digest": [0, "IL DIGEST x\nSESSION\n  task: t\n  next: n\n"], "idle": [0], "turn": [10]}
    state.update(st)
    return {"name": name, "script": script, "argv": argv, "env": env or {}, "files": list(files), "state": state}


X = "tm-x-01"
DATG = ["proj/.trusty-mpm/datg/state.json"]
REL = [
    ccase("rel_plain", "session-relaunch.sh", [X], {X: cpane()}),
    ccase("rel_already_at_shell", "session-relaunch.sh", [X], {X: cpane(cmd="zsh")}),
    ccase("rel_suggestion_box", "session-relaunch.sh", [X], {X: cpane(sugg="run the tests")}),
    ccase("rel_typed_draft", "session-relaunch.sh", [X], {X: cpane(text="half a draft")}),
    ccase("rel_busy_box", "session-relaunch.sh", [X], {X: cpane(lines=["✶ Thinking… (3s · ↓ 10 tokens)"])}),
    ccase("rel_capture_missing", "session-relaunch.sh", [X], {X: cpane(fail=True)}),
    ccase("rel_dialog_stops", "session-relaunch.sh", [X], {X: cpane(on_exit="dialog")}),
    ccase("rel_dialog_stop_tasks", "session-relaunch.sh", ["--stop-tasks", X], {X: cpane(on_exit="dialog")}),
    ccase("rel_exit_stuck", "session-relaunch.sh", [X], {X: cpane(on_exit="stuck", lines=["a", "  ", "b"])}),
    ccase("rel_launch_timeout", "session-relaunch.sh", [X], {X: cpane(on_tm="stuck")}),
    ccase("rel_rename_not_echoed", "session-relaunch.sh", [X], {X: cpane(drop=["/rename"])}),
    ccase("rel_resume_not_echoed", "session-relaunch.sh", [X], {X: cpane(drop=["/tm-session-resume"])}),
    ccase("rel_rc_url", "session-relaunch.sh", ["--rc", X], {X: cpane(rc="url")}),
    ccase("rel_rc_active", "session-relaunch.sh", ["--rc", X], {X: cpane(rc_on=True)}),
    ccase("rel_rc_dialog", "session-relaunch.sh", ["--rc", X], {X: cpane(rc="dialog")}),
    ccase("rel_rc_not_confirmed", "session-relaunch.sh", ["--rc", X], {X: cpane()}),
    ccase("rel_snap", "session-relaunch.sh", [X], {X: cpane()}, env={"SNAP": "ROOT/snap/s1.md"}),
    ccase("rel_socket", "session-relaunch.sh", [X], {X: cpane()}, env={"TMUX_SOCKET": "/tmp/control-fixture.sock"}),
    ccase("rel_log_argument", "session-relaunch.sh", [X, "ROOT/logs/r.log"], {X: cpane()}),
    ccase("rel_il_datg", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane()}, files=DATG),
    ccase("rel_il_brief_dir", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane()}, files=DATG,
          env={"RELAUNCH_BRIEF_DIR": "ROOT/briefs2"}),
    ccase("rel_il_missing_dir", "session-relaunch.sh", ["--il", "ROOT/nope", X], {X: cpane()}),
    ccase("rel_il_no_ledger", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane()}, files=["proj/"]),
    ccase("rel_il_dbatg_one", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane()},
          files=["proj/.trusty-mpm/dbatg/u1/state.json", "proj/.trusty-mpm/dbatg/u1/cron-prompts.md",
                 "proj/.trusty-mpm/dbatg/.hidden/state.json", "proj/.trusty-mpm/dbatg/u2/"]),
    ccase("rel_il_dbatg_no_crons", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane()},
          files=["proj/.trusty-mpm/dbatg/u1/state.json"]),
    ccase("rel_il_dbatg_two", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane()},
          files=["proj/.trusty-mpm/dbatg/u1/state.json", "proj/.trusty-mpm/dbatg/u2/state.json"]),
    ccase("rel_il_session_datg", "session-relaunch.sh", ["--il", "ROOT/proj", "--il-session", "s1", X], {X: cpane()},
          files=["proj/.trusty-mpm/datg/s1/state.json", "proj/.trusty-mpm/dbatg/s1/state.json"]),
    ccase("rel_il_session_dbatg", "session-relaunch.sh", ["--il", "ROOT/proj", "--il-session", "s1", X],
          {X: cpane()}, files=["proj/.trusty-mpm/dbatg/s1/state.json"]),
    ccase("rel_il_session_missing", "session-relaunch.sh", ["--il", "ROOT/proj", "--il-session", "s1", X],
          {X: cpane()}, files=DATG),
    ccase("rel_il_sync_fails", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane()}, files=DATG, sync=1),
    ccase("rel_il_render_empty", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane()}, files=DATG,
          render="empty"),
    ccase("rel_il_long_text", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane()}, files=DATG,
          render="long"),
    ccase("rel_il_not_echoed", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane(drop=["[Synth"])},
          files=DATG),
    ccase("rel_il_skip_typed", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane(text="draft")},
          files=DATG),
    ccase("rel_usage_il_no_value", "session-relaunch.sh", ["--il"], {X: cpane()}),
    ccase("rel_usage_il_session_no_value", "session-relaunch.sh", ["--il", "ROOT/proj", "--il-session"],
          {X: cpane()}),
    ccase("rel_usage_il_session_without_il", "session-relaunch.sh", ["--il-session", "s1", X], {X: cpane()}),
    ccase("rel_usage_il_session_slash", "session-relaunch.sh", ["--il", "ROOT/proj", "--il-session", "a/b", X],
          {X: cpane()}),
    ccase("rel_usage_il_session_dotdot", "session-relaunch.sh", ["--il", "ROOT/proj", "--il-session", "..", X],
          {X: cpane()}),
    ccase("rel_missing_session", "session-relaunch.sh", [], {X: cpane()}),
    # #12433: the bundled marker name and config refusal (#10571 S2).
    ccase("rel_il_owner_unset", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane()},
          files=DATG + ["local/architect.json={\"dashboard_port\": 7890}"]),
    ccase("rel_il_owner_env", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane()}, files=DATG,
          env={"ARCHITECT_OWNER_NAME": "Envy"}),
    ccase("rel_il_config_broken", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane()},
          files=DATG + ["local/architect.json={\"dashboard_port\": 0}"]),
    ccase("rel_il_config_not_json", "session-relaunch.sh", ["--il", "ROOT/proj", X], {X: cpane()},
          files=DATG + ["local/architect.json={oops"]),
]
# #12433: an --il case reads owner_name from the config; a case naming no config gets a synthetic owner.
for _c in REL:
    if "--il" in _c["argv"] and not any(f.startswith("local/architect.json") for f in _c["files"]):
        _c["files"].append(OWNER_CFG)

A = "tm-architect"
IDLE3 = {"idle": [0], "turn": [10]}
SC = [
    ccase("sc_stale", "self-clear.sh", ["--live"], {A: cpane()}, fresh=1),
    ccase("sc_unreadable", "self-clear.sh", ["--live"], {A: cpane()}, fresh=2),
    ccase("sc_none_recorded", "self-clear.sh", ["--live"], {A: cpane()},
          digest=[0, "IL DIGEST x\nSESSION\n  none recorded\nTASKS\n"]),
    ccase("sc_digest_fails", "self-clear.sh", ["--live"], {A: cpane()}, digest=[2, "partial\n"]),
    ccase("sc_digest_empty", "self-clear.sh", ["--live"], {A: cpane()}, digest=[0, "\n"]),
    ccase("sc_dry_run", "self-clear.sh", [], {A: cpane()}),
    ccase("sc_dry_run_other_flag", "self-clear.sh", ["--now"], {A: cpane()}),
    ccase("sc_live_ok", "self-clear.sh", ["--live"], {A: cpane()}, files=["inbox/"], **IDLE3),
    ccase("sc_live_no_inbox", "self-clear.sh", ["--live"], {A: cpane()}, **IDLE3),
    ccase("sc_idle_resets", "self-clear.sh", ["--live"], {A: cpane()}, files=["inbox/"], idle=[0, 1, 0, 0, 0]),
    ccase("sc_never_idle", "self-clear.sh", ["--live"], {A: cpane()}, files=["inbox/"],
          env={"SELF_CLEAR_TRIES": "4"}, idle=[1]),
    ccase("sc_typed_box_never_idle", "self-clear.sh", ["--live"], {A: cpane(text="a draft")}, files=["inbox/"],
          env={"SELF_CLEAR_TRIES": "2", "SELF_CLEAR_POLL": "0"}),
    ccase("sc_poll_line_cleared", "self-clear.sh", ["--live"],
          {A: cpane(text="[poll05:00Z] 2 new alerts -> inbox/alerts.jsonl")}, files=["inbox/"]),
    ccase("sc_suggestion_box", "self-clear.sh", ["--live"], {A: cpane(sugg="try this")}, files=["inbox/"]),
    ccase("sc_not_idle_after_clear", "self-clear.sh", ["--live"], {A: cpane()}, files=["inbox/"],
          env={"SELF_CLEAR_TRIES": "3"}, turn=[0]),
    ccase("sc_turn_unknown_is_idle", "self-clear.sh", ["--live"], {A: cpane()}, files=["inbox/"], turn=[3]),
    ccase("sc_echo_mismatch_cleared", "self-clear.sh", ["--live"], {A: cpane(drop=["/clear"])}, files=["inbox/"]),
    ccase("sc_echo_mismatch_stuck", "self-clear.sh", ["--live"], {A: cpane(mangle=["/clear"], cu_ignored=True)},
          files=["inbox/"]),
    ccase("sc_resume_mismatch", "self-clear.sh", ["--live"], {A: cpane(drop=["Resume"])}, files=["inbox/"]),
    ccase("sc_lock_held_live", "self-clear.sh", ["--live"], {A: cpane()}, files=["inbox/self-clear.lock/pid=<LIVE>"]),
    ccase("sc_lock_stale", "self-clear.sh", ["--live"], {A: cpane()}, files=["inbox/self-clear.lock/pid=<DEAD>"]),
    ccase("sc_lock_not_a_pid", "self-clear.sh", ["--live"], {A: cpane()}, files=["inbox/self-clear.lock/pid=abc"]),
    ccase("sc_lock_empty_pid", "self-clear.sh", ["--live"], {A: cpane()}, files=["inbox/self-clear.lock/"]),
    ccase("sc_env_session_socket_paths", "self-clear.sh", ["--live"], {"tm-arch-2": cpane()}, files=["inbox/", "x/"],
          env={"ARCHITECT_SESSION": "tm-arch-2", "TMUX_SOCKET": "/tmp/control-fixture.sock",
               "SELF_CLEAR_LOCK": "ROOT/x/lock", "SELF_CLEAR_SUPPRESS": "ROOT/x/suppress", "SELF_CLEAR_ECHO": "0",
               "SELF_CLEAR_SETTLE": "0.5", "SELF_CLEAR_POLL": "2"}),
]

SOCK = {"TMUX_SOCKET": "/tmp/fleet-fixture.sock"}
AB2 = {"tm-a": cpane(lines=["Claude Code v9"]), "tm-b": cpane(lines=["Claude Code v9"], pane_pid="5252")}
LAB = [{"out": "tm-a\ntm-b\n", "exit": 0}]
FL = [
    ccase("fl_ok", "fleet-restart.sh", ["tm-a", "tm-b"], AB2, env=SOCK, list=LAB),
    ccase("fl_unlisted_refused", "fleet-restart.sh", ["tm-a", "tm-b"], AB2, env=SOCK,
          list=[{"out": "tm-a\ntm-c\ntm-b\n", "exit": 0}]),
    ccase("fl_force", "fleet-restart.sh", ["--force", "tm-a"], AB2, env=SOCK, list=LAB),
    ccase("fl_list_fails", "fleet-restart.sh", ["tm-a"], AB2, env=SOCK, list=[{"out": "tm-a\n", "exit": 1}]),
    ccase("fl_list_empty", "fleet-restart.sh", ["tm-a"], AB2, env=SOCK, list=[{"out": "\n", "exit": 0}]),
    ccase("fl_wait_found", "fleet-restart.sh", ["--wait-server", "6", "tm-a", "tm-b"], AB2, env=SOCK,
          list=LAB + [{"out": "", "exit": 1}, {"out": "", "exit": 1}, {"out": "tm-a\n", "exit": 0}]),
    ccase("fl_wait_timeout", "fleet-restart.sh", ["--wait-server", "03", "tm-a", "tm-b"], AB2, env=SOCK,
          list=LAB + [{"out": "", "exit": 1}]),
    ccase("fl_wait_bad", "fleet-restart.sh", ["--wait-server", "x", "tm-a"], AB2, env=SOCK, list=LAB),
    ccase("fl_wait_missing", "fleet-restart.sh", ["--wait-server"], AB2, env=SOCK, list=LAB),
    ccase("fl_prompt_timeout", "fleet-restart.sh", ["tm-a", "tm-b"],
          {"tm-a": AB2["tm-a"], "tm-b": cpane(lines=["booting"])}, env=SOCK, list=LAB),
    ccase("fl_rc", "fleet-restart.sh", ["--rc", "tm-a"], {"tm-a": cpane(lines=["Claude Code v9"], rc="url")},
          env=SOCK, list=[{"out": "tm-a\n", "exit": 0}]),
    ccase("fl_rc_rename_not_echoed", "fleet-restart.sh", ["--rc", "tm-a"],
          {"tm-a": cpane(lines=["Claude Code v9"], rc="url", drop=["/rename"])}, env=SOCK,
          list=[{"out": "tm-a\n", "exit": 0}], **{"tm_out": ""}),
    ccase("fl_socket_from_display", "fleet-restart.sh", ["tm-a", "tm-b"], AB2, list=LAB,
          socket_path="/tmp/fleet-display.sock\n"),
    ccase("fl_socket_default", "fleet-restart.sh", ["tm-a", "tm-b"], AB2, list=LAB),
    ccase("fl_no_sessions_force", "fleet-restart.sh", ["--force"], AB2, env=SOCK, list=LAB),
    ccase("fl_resume_output_tail", "fleet-restart.sh", ["tm-a", "tm-b"], AB2, env=SOCK, list=LAB,
          tm_out="warn: slow\nerror: no session {s}\n", kill_exit=1),
]


def lay(root, files, live_pid, dead_pid):
    for f in files:
        path, _, body = f.partition("=")
        full = os.path.join(root, path)
        if path.endswith("/"):
            os.makedirs(full, exist_ok=True)
            continue
        os.makedirs(os.path.dirname(full), exist_ok=True)
        body = body.replace("<LIVE>", str(live_pid)).replace("<DEAD>", str(dead_pid))
        open(full, "w").write(body or "{}")


def dead_pid():
    p = subprocess.Popen(["true"])
    p.wait()
    return p.pid


def run_ctrl(c):
    root = os.path.realpath(tempfile.mkdtemp())
    sd = os.path.join(root, "stubdir")
    sdir = os.path.join(root, "scripts")
    os.makedirs(sd)
    os.makedirs(sdir)
    for n in CTRL_RAN:
        body = open(os.path.join(SCRIPTS, n)).read()
        if n == "session-relaunch.sh":
            # #12289: the relay marker's owner name becomes a synthetic one.
            body = re.sub(r"\[\w+ Architect \$\(date", "[Synth Architect $(date", body)
        open(os.path.join(sdir, n), "w").write(body)
        os.chmod(os.path.join(sdir, n), 0o755)
    if c["script"] == "session-relaunch.sh":
        for n in REL_BUNDLE:
            shutil.copy2(os.path.join(BSRC, n), os.path.join(sdir, n))
    for n in CTRL_STUBBED:
        open(os.path.join(sdir, n), "w").write(STUB_PY)
    live, dead = os.getpid(), dead_pid()
    lay(root, c["files"], live, dead)
    json.dump(c["state"], open(os.path.join(sd, "state.json"), "w"))
    b = stub(root, {"tmux": STUB_CTRL, **STUB_SH})
    sub = lambda v: v.replace("ROOT", root)
    env = {"PATH": b + ":" + REAL_PATH, "HOME": root, "STUB_DIR": sd, "LANG": "en_US.UTF-8",
           "LC_ALL": "en_US.UTF-8", **{k: sub(v) for k, v in c["env"].items()}}
    p = subprocess.run(["bash", os.path.join(sdir, c["script"]), *map(sub, c["argv"])], env=env,
                       capture_output=True, cwd=root, timeout=120)
    calls = [json.loads(l) for l in open(os.path.join(sd, "calls.jsonl"))] if os.path.exists(
        os.path.join(sd, "calls.jsonl")) else []

    def n(t):
        return t.replace(root, "ROOT").replace(str(live), "PID")

    logs = {}
    for rel in ("inbox/relaunch.log", "logs/r.log", "inbox/self-clear.log", "inbox/restart.log"):
        if os.path.exists(os.path.join(root, rel)):
            logs[rel] = n(open(os.path.join(root, rel)).read())
    st = json.load(open(os.path.join(sd, "state.json")))
    exists = {f: os.path.exists(os.path.join(root, f)) for f in
              ("inbox/self-clear.lock", "inbox/wake-suppress", "x/lock", "x/suppress")}
    err = p.stderr.decode()
    res = dict(c, stdout=n(p.stdout.decode()), stderr=n(err), code=p.returncode,
               calls=json.loads(n(json.dumps(calls, ensure_ascii=False))), logs=logs, exists=exists,
               sent={k: [n(x) for x in v["sent"]] for k, v in st["panes"].items()})
    if c["name"] == "rel_missing_session":
        res["stderr"] = "UNBOUND " + err.strip().rsplit(": ", 1)[-1]
    shutil.rmtree(root)
    return res


if MODE == "control":
    doc = {
        "source": {"repo": LABEL, "sha": SHA,
                   "scripts": {f"scripts/{x}": {"repo": LABEL, "sha": SHA, "blob": blob(x)} for x in CTRL_RAN},
                   "stubbed": {f"scripts/{x}": {"repo": LABEL, "sha": SHA, "blob": blob(x)} for x in CTRL_STUBBED}},
        **({"bundled_source": freeze_source.bundled_source(TOOLS, BUNDLED, REL_BUNDLE)} if REL_BUNDLE else {}),
        "now": NOW.timestamp(),
        "relaunch": [run_ctrl(c) for c in REL],
        "self_clear": [run_ctrl(c) for c in SC],
        "fleet": [run_ctrl(c) for c in FL],
    }
    shutil.rmtree(EXPORT)
    json.dump(doc, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    sys.exit(0)

doc = {
    "source": {"repo": LABEL, "sha": SHA,
               "scripts": {f"scripts/{n}": {"repo": LABEL, "sha": SHA, "blob": blob(n)} for n in RAN}},
    **({"bundled_source": freeze_source.bundled_source(TOOLS, BUNDLED, FROM_BUNDLE)} if FROM_BUNDLE else {}),
    "now": NOW.timestamp(),
    "governor": [run_gov(c) for c in GOV],
    "send": [run_send(c) for c in SEND],
    "turn": [run_turn(*t) for t in TURN],
    "check": [run_check(*c) for c in CHECKS],
    "cli": [run_cli(*c) for c in CLI],
}
shutil.rmtree(EXPORT)
json.dump(doc, sys.stdout, indent=1, ensure_ascii=False)
sys.stdout.write("\n")
