"""Records the rc goldens for tests/rc_parity.rs (#12281).

Usage: python3 gen.py <architect checkout> <freeze sha> > golden.json
Exports `scripts/` at the freeze commit (`git archive`) and runs the frozen
rc-restore.sh, rc-disconnect.sh (both source rc-lib.sh and run
input-state.py) and rc_urls.py as subprocesses. A stub `tmux`, `sleep` and
`date` come first on PATH: tmux answers from the case's scenario and logs
its argv, sleep logs its argument, date prints 12:00:00Z.
Scenario: `sessions` (has-session exits 0 for `=<name>` in it), `display`
(the pane's foreground command) and `caps`, the screen each capture-pane call
returns in turn (the last one repeats; null exits 1). A capture without -e
loses its SGR escapes, as tmux's does; `<0xff>` in a screen is the byte 0xff.
The golden's `source` records the repo (the checkout's directory name, never
a path), the full freeze sha, and every script that ran with its blob id.
"""
import json, os, re, shutil, subprocess, sys, tempfile

REPO = sys.argv[1]
SHA = subprocess.check_output(["git", "-C", REPO, "rev-parse", sys.argv[2] + "^{commit}"], text=True).strip()
LABEL = os.path.basename(subprocess.check_output(["git", "-C", REPO, "rev-parse", "--show-toplevel"], text=True).strip())
EXPORT = os.path.realpath(tempfile.mkdtemp())
subprocess.run(f"git -C '{REPO}' archive {SHA} scripts | tar -x -C '{EXPORT}'", shell=True, check=True)
SCRIPTS = os.path.join(EXPORT, "scripts")
RAN = ["rc-lib.sh", "rc-restore.sh", "rc-disconnect.sh", "rc_urls.py", "input-state.py"]

STUB_TMUX = r'''#!/usr/bin/env python3
import json, os, re, sys
a = sys.argv[1:]
d = os.environ["STUB_DIR"]
with open(os.path.join(d, "calls.jsonl"), "a") as f:
    f.write(json.dumps(a) + "\n")
if a[:1] == ["-S"]:
    a = a[2:]
sc = json.load(open(os.path.join(d, "scenario.json")))
verb = a[0]
if verb == "has-session":
    sys.exit(0 if a[2][1:] in sc["sessions"] else 1)
if verb == "display":
    print(sc["display"])
    sys.exit(0)
if verb == "capture-pane":
    n_path = os.path.join(d, "n")
    n = int(open(n_path).read()) if os.path.exists(n_path) else 0
    open(n_path, "w").write(str(n + 1))
    caps = sc["caps"]
    name = caps[min(n, len(caps) - 1)]
    if name is None:
        sys.exit(1)
    text = sc["screens"][name]
    if "-e" not in a:
        text = re.sub(r"\x1b\[[0-9;]*m", "", text)
    sys.stdout.buffer.write(text.encode().replace(b"<0xff>", b"\xff"))
    sys.exit(0)
sys.exit(0)
'''
STUB_SLEEP = '''#!/bin/sh
printf '["sleep", "%s"]\\n' "$1" >> "$STUB_DIR/calls.jsonl"
'''
STUB_DATE = '''#!/bin/sh
echo 12:00:00Z
'''

RULE = "─" * 40
OLD = "https://claude.ai/code/session_FIXTURE0001"
NEW = "https://claude.ai/code/session_FIXTURE0002"
RC_STATUS = "  ⏵⏵ accept edits on · /rc"


def screen(box="", status="  ? for shortcuts", above="✻ Worked for 3s", body="Earlier output"):
    return f"{body}\n\n{above}\n{RULE}\n❯ {box}\n{RULE}\n{status}\n"


def dialog(on_disconnect):
    pick = lambda line, here: ("❯ " if here else "  ") + line
    return ("Remote Control\n\n  Connected as tm-demo-01\n\n"
            + pick("Show QR code", not on_disconnect) + "\n"
            + pick("Disconnect this session", on_disconnect) + "\n  Cancel\n")


SCREENS = {
    "empty": screen(),
    "sugg": screen("\x1b[2mtry the tests\x1b[0m"),
    "draft": screen("half-written note"),
    "rename": screen("/rename tm-demo-01"),
    "rename_twice": screen("/rename tm-demo-01/rename tm-demo-01"),
    "rc_typed": screen("/remote-control tm-demo-01"),
    "rc_menu": screen("/remote-control tm-demo-01    Connect this session to the app"),
    "busy_esc": screen(status="  esc to interrupt"),
    "busy_turn": screen(above="✶ Thinking… (3s · ↓ 10 tokens)"),
    "rc_on": screen(status=RC_STATUS),
    "rc_on_url": screen(status=RC_STATUS, body="Remote Control: " + OLD),
    "rc_on_draft": screen("half-written note", status=RC_STATUS),
    "rc_on_busy": screen(status=RC_STATUS, above="✶ Thinking… (3s · ↓ 10 tokens)"),
    "rc_bare": screen("/remote-control", status=RC_STATUS),
    "rc_failed": screen(status="  ⏵⏵ accept edits on · /rc failed"),
    "url_old": screen(body="Remote Control: " + OLD),
    "url_new": screen(body="Remote Control: " + NEW),
    "url_wild": screen(body="Odd: https://claudeXai/code/session_ end"),
    "dialog": dialog(False),
    "dialog_disc": dialog(True),
    "cont": "Enable Remote Control?\n\n❯ Continue\n  Cancel\n",
    "bad_utf8": screen(body="bytes <0xff> here"),
}

S1 = ["tm-demo-01"]
FRESH = ["empty", "empty", "rename", "url_old", "url_old", "rc_typed", "url_old", "url_old", "url_old", "url_new"]
ACTIVE = ["empty", "empty", "rename", "rc_on", "rc_on"]
DISC = ["rc_on", "rc_on", "rc_bare", "dialog", "dialog", "dialog_disc", "dialog_disc", "empty"]
T3 = {"RC_ECHO_TRIES": "3"}


def case(name, script, argv, caps=(), sessions=S1, display="claude", env=T3):
    return {"name": name, "script": script, "argv": argv, "env": dict(env),
            "scenario": {"sessions": sessions, "display": display, "caps": list(caps)}}


R, D = "rc-restore.sh", "rc-disconnect.sh"
CASES = [
    case("restore_restored", R, S1, FRESH),
    case("restore_restored_socket", R, S1, FRESH, env={**T3, "TMUX_SOCKET": "/tmp/rc-fixture.sock"}),
    case("restore_restored_default_tries_half_second", R, S1, FRESH, env={"RC_ECHO_SLEEP": "0.5"}),
    case("restore_skipped_shell", R, S1, display="zsh"),
    case("restore_skipped_login_shell", R, S1, display="-zsh"),
    case("restore_skipped_esc_to_interrupt", R, S1, ["busy_esc"]),
    case("restore_skipped_input_busy", R, S1, ["busy_turn"]),
    case("restore_skipped_typed", R, S1, ["draft"]),
    case("restore_skipped_input_missing", R, S1, ["empty", None]),
    case("restore_failed_no_session", R, S1, sessions=[]),
    case("restore_failed_rename_not_echoed_ours", R, S1, ["empty", "empty", "rename_twice"]),
    case("restore_failed_rename_not_echoed_user_draft", R, S1, ["empty", "empty", "draft"]),
    case("restore_failed_remote_control_not_echoed", R, S1, ["empty", "empty", "rename", "empty"]),
    case("restore_failed_rc_not_confirmed", R, S1, ["empty", "empty", "rename", "url_old", "url_old", "rc_typed", "url_old"]),
    case("restore_failed_rc_failed_status", R, S1, ["empty", "empty", "rename", "rc_failed", "rc_failed", "rc_typed", "rc_failed"]),
    case("restore_rc_already_active", R, S1, ACTIVE),
    case("restore_rc_already_active_keeps_url", R, S1, ["sugg", "sugg", "rename", "rc_on_url", "rc_on_url"]),
    case("restore_dialog", R, S1, ["empty", "empty", "rename", "url_old", "url_old", "rc_typed", "dialog"]),
    case("restore_continue_prompt", R, S1, ["empty", "empty", "rename", "empty", "empty", "rc_menu", "empty", "cont", "url_new"]),
    case("restore_grep_url_wildcard", R, S1, ["empty", "empty", "rename", "empty", "empty", "rc_typed", "empty", "empty", "url_wild"]),
    case("restore_non_utf8_pane", R, S1, ["bad_utf8"]),
    case("restore_many_failed_wins", R, ["tm-demo-01", "tm-gone-02", "tm-demo-03"], ACTIVE + ["draft"], sessions=["tm-demo-01", "tm-demo-03"]),
    case("restore_many_skipped", R, ["tm-demo-01", "tm-demo-03"], ACTIVE + ["draft"], sessions=["tm-demo-01", "tm-demo-03"]),
    case("restore_no_args", R, []),
    case("disconnect_no_session", D, S1, sessions=[]),
    case("disconnect_already_off", D, S1, ["empty"]),
    case("disconnect_skipped_typed", D, S1, ["rc_on", "rc_on_draft"]),
    case("disconnect_skipped_busy", D, S1, ["rc_on", "rc_on_busy"]),
    case("disconnect_disconnected", D, S1, DISC),
    case("disconnect_disconnected_socket", D, S1, DISC, env={**T3, "TMUX_SOCKET": "/tmp/rc-fixture.sock"}),
    case("disconnect_still_active", D, S1, DISC[:-1] + ["rc_on"]),
    case("disconnect_no_disconnect_option", D, S1, ["rc_on", "rc_on", "rc_bare", "rc_on"]),
    case("disconnect_not_echoed", D, S1, ["rc_on", "rc_on", "rc_on"]),
    case("disconnect_missing_arg", D, []),
    case("disconnect_empty_arg", D, [""]),
]

URL_LOG = (
    b"12:00:00Z tm-demo-01 rc: https://claude.ai/code/session_FIXTURE0001\n"
    b"12:01:00Z tm-demo-02 rc: https://claude.ai/code/session_FIXTURE0002\n"
    b"12:02:00Z tm-demo-01 sent /rename tm-demo-01\n"
    b"12:03:00Z tm-demo-01 rc: https://claude.ai/code/session_FIXTURE0003  \n"
    b"12:04:00Z tm-demo-01 rc: https://claude.ai/code/session_FIXTURE0004 extra\n"
    b"12:05:00Z\ttm-demo-01 rc: https://claude.ai/code/session_FIXTURE0005\n"
    b"tm-demo-01 rc: https://claude.ai/code/session_FIXTURE0006\n"
    b"12:06:00Z tm-demo-03 rc: https://claude.ai/code/session_FIXTURE0007\r\n"
    b"12:07:00Z tm-demo-01 rc: https://claudeXai/code/session_FIXTURE0008\n"
    b"12:08:00Z tm-demo-01 rc: already-active\n"
    b"12:09:00Z tm-demo-04 rc: https://claude.ai/code/session_FIXTURE0009\x0b\n"
    b"\xff\xfe junk\n"
    b"12:10:00Z tm-demo-05 rc: https://claude.ai/code/session_FIXTURE0010"
)
URL_CASES = [
    ("url_newest_wins", ["tm-demo-01"], True),
    ("url_other_session", ["tm-demo-02"], True),
    ("url_crlf_line", ["tm-demo-03"], True),
    ("url_vertical_tab", ["tm-demo-04"], True),
    ("url_last_line_no_newline", ["tm-demo-05"], True),
    ("url_none", ["tm-none-09"], True),
    ("url_regex_escaped", ["tm.demo-01"], True),
    ("url_missing_log", ["tm-demo-01"], False),
    ("url_no_args", [], True),
    ("url_two_args", ["tm-demo-01", "tm-demo-02"], True),
]


def stub_bin(root):
    b = os.path.join(root, "bin")
    os.makedirs(b)
    for name, body in (("tmux", STUB_TMUX), ("sleep", STUB_SLEEP), ("date", STUB_DATE)):
        p = os.path.join(b, name)
        open(p, "w").write(body)
        os.chmod(p, 0o755)
    return b


def run_case(c):
    root = os.path.realpath(tempfile.mkdtemp())
    stub = os.path.join(root, "stub")
    os.makedirs(stub)
    sc = dict(c["scenario"], screens=SCREENS)
    json.dump(sc, open(os.path.join(stub, "scenario.json"), "w"))
    log = os.path.join(root, "logs", "relaunch.log")
    os.makedirs(os.path.dirname(log))
    env = {"PATH": stub_bin(root) + ":" + os.environ["PATH"], "HOME": root, "STUB_DIR": stub,
           "RC_RESTORE_LOG": log, "LANG": "en_US.UTF-8", "LC_ALL": "en_US.UTF-8", **c["env"]}
    p = subprocess.run([os.path.join(SCRIPTS, c["script"]), *c["argv"]], env=env, capture_output=True)
    calls_path = os.path.join(stub, "calls.jsonl")
    calls = [json.loads(l) for l in open(calls_path)] if os.path.exists(calls_path) else []
    # A traceback names interpreter paths; only its presence is recorded.
    norm = lambda b: "TRACEBACK" if b"Traceback" in b else b.decode().replace(SCRIPTS, "SCRIPTS").replace(root, "ROOT")
    out = {
        "name": c["name"], "verb": "restore" if c["script"] == R else "disconnect",
        "argv": c["argv"], "env": c["env"], "scenario": c["scenario"],
        "calls": calls, "stdout": norm(p.stdout), "stderr": norm(p.stderr), "code": p.returncode,
        "log": open(log).read() if os.path.exists(log) else None,
    }
    shutil.rmtree(root)
    return out


def run_url(name, argv, with_log):
    root = os.path.realpath(tempfile.mkdtemp())
    log = os.path.join(root, "relaunch.log")
    if with_log:
        open(log, "wb").write(URL_LOG)
    env = {"PATH": os.environ["PATH"], "RC_URL_LOG": log}
    p = subprocess.run([sys.executable, os.path.join(SCRIPTS, "rc_urls.py"), *argv], env=env, capture_output=True)
    shutil.rmtree(root)
    return {"name": name, "verb": "url", "argv": argv, "with_log": with_log,
            "stdout": p.stdout.decode(), "stderr": p.stderr.decode(), "code": p.returncode}


def blob(name):
    return subprocess.check_output(["git", "-C", REPO, "rev-parse", f"{SHA}:scripts/{name}"], text=True).strip()


doc = {
    "source": {"repo": LABEL, "sha": SHA,
               "scripts": {f"scripts/{n}": {"repo": LABEL, "sha": SHA, "blob": blob(n)} for n in RAN}},
    "screens": SCREENS,
    "url_log_hex": URL_LOG.hex(),
    "cases": [run_case(c) for c in CASES] + [run_url(*u) for u in URL_CASES],
}
shutil.rmtree(EXPORT)
json.dump(doc, sys.stdout, indent=1, ensure_ascii=False)
sys.stdout.write("\n")
