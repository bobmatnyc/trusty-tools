"""Records the session goldens for tests/session_parity.rs (#12289).

Usage: python3 -I gen.py <architect checkout> <freeze sha> > golden.json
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

REPO = sys.argv[1]
SHA = subprocess.check_output(["git", "-C", REPO, "rev-parse", sys.argv[2] + "^{commit}"], text=True).strip()
LABEL = os.path.basename(subprocess.check_output(["git", "-C", REPO, "rev-parse", "--show-toplevel"], text=True).strip())
EXPORT = os.path.realpath(tempfile.mkdtemp())
subprocess.run(f"git -C '{REPO}' archive {SHA} scripts | tar -x -C '{EXPORT}'", shell=True, check=True)
SCRIPTS = os.path.join(EXPORT, "scripts")
RAN = ["effort-governor.py", "effort-send.sh", "turn-active.py", "architect-idle.py",
       "usage.py", "input-state.py", "fleet-classify.py", "self-ctx.py"]
REAL_PATH = os.environ["PATH"]

NOW = datetime(2026, 10, 11, 5, 0, tzinfo=timezone.utc)
R5 = "2026-10-11T07:20:00Z"
RW = "2026-10-17T15:00:00Z"
A1, A2 = "acct-one@example.invalid", "acct-two@example.invalid"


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


doc = {
    "source": {"repo": LABEL, "sha": SHA,
               "scripts": {f"scripts/{n}": {"repo": LABEL, "sha": SHA, "blob": blob(n)} for n in RAN}},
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
