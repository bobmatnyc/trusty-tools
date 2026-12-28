"""rc-lib.sh against a fake tmux: rc_connect (fresh, already active, dialog) and rc_send_cmd echo checks."""
import json
import os
import stat
import subprocess

import pytest

HERE = os.path.dirname(os.path.abspath(__file__))
# #10571 S1: the shipped layout keeps the modules in ../scripts, the tests in tests/.
LIB = os.path.join(os.path.dirname(HERE), "scripts", "rc-lib.sh")

FAKE_TMUX = r'''#!/usr/bin/env python3
import json, sys
SF = __STATE__
st = json.load(open(SF))
a = sys.argv[1:]
if a[:1] == ["-S"]:
    a = a[2:]
# #14264: the pane is always scrolled up, so keys sent without leaving copy mode first are lost. As in tmux, an
# argument's last ";" ends the command, and "\;" is a typed one.
if a[0] == "copy-mode" and ";" in a:
    a = [x[:-2] + ";" if x.endswith("\\;") else x.removesuffix(";") for x in a[a.index(";") + 1:]]
elif a[0] == "send-keys":
    sys.exit(0)
cmd = a[0]
R = "-" * 20
def save(): json.dump(st, open(SF, "w"))
if cmd == "capture-pane":
    out = ["https://claude.ai/code/session_OLD1" if st["active"] else ""]
    if st["mode"] == "dialog":
        out += ["Remote Control", ("❯ " if st["sel"] == 0 else "  ") + "Disconnect this session",
                ("❯ " if st["sel"] == 1 else "  ") + "Show QR code",
                ("❯ " if st["sel"] == 2 else "  ") + "Continue"]
    else:
        if st["msg"]:
            out.append(st["msg"])
        if st["url"]:
            out.append(st["url"])
        out += [R, "❯ " + st["input"] + st.get("menu", ""), R]
        if st.get("footer", True):
            out.append("  ⏵⏵ bypass permissions on · " + ("/rc" if st["active"] else "/rc failed"))
    print("\n".join(out))
elif cmd == "send-keys":
    keys = a[3:]
    if keys[0] == "-l":
        st["input"] += keys[1]
    elif keys[0] == "C-u":
        st["input"] = ""; st["cu"] = st.get("cu", 0) + 1
    elif keys[0] == "Up":
        if not st["stuck"]:
            st["sel"] = max(0, st["sel"] - 1)
    elif keys[0] == "Escape":
        st["mode"] = "prompt"; st["esc"] = True
    elif keys[0] == "Enter":
        st["enters"] = st.get("enters", 0) + 1
        if st.get("deaf"):   # #14264: tmux exits 0 and the pane takes nothing; a late menu column may appear
            st["menu"] = st.get("late_menu", "")
        elif st["mode"] == "dialog":
            if st["sel"] == 0:
                st["active"] = False; st["msg"] = "Remote Control disconnected."
            st["mode"] = "prompt"
        elif st["input"].startswith("/remote-control "):
            st["cmds"].append(st["input"]); st["input"] = ""; st["msg"] = ""
            if st["active"]:
                st["mode"] = "dialog"; st["sel"] = 2
            else:
                st["active"] = True; st["url"] = "https://claude.ai/code/session_NEW9"
        else:
            st["input"] = ""
    save()
'''


def _run(tmp_path, active, stuck=False, call="rc_connect", **extra):
    bindir = tmp_path / "bin"
    bindir.mkdir()
    state = tmp_path / "state.json"
    state.write_text(json.dumps({**dict(active=active, mode="prompt", sel=2, input="", msg="",
                                        url="", cmds=[], stuck=stuck, esc=False), **extra}))
    for name, body in (("tmux", FAKE_TMUX.replace("__STATE__", repr(str(state)))),
                       ("sleep", "#!/bin/sh\nexit 0\n")):
        p = bindir / name
        p.write_text(body)
        p.chmod(p.stat().st_mode | stat.S_IEXEC)
    script = f'. "{LIB}"; s=tm-x; t="=tm-x:"; log() {{ :; }}; RC_ECHO_TRIES=2; {call}; echo "rc=$? url=$RC_URL fail=$RC_FAIL"'
    env = dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}")
    out = subprocess.run(["bash", "-c", script], env=env, capture_output=True, text=True, timeout=60)
    return out.stdout.strip(), json.loads(state.read_text())


def test_fresh_connect_names_session(tmp_path):
    out, st = _run(tmp_path, active=False)
    assert out == "rc=0 url=https://claude.ai/code/session_NEW9 fail="
    assert st["cmds"] == ["/remote-control tm-x"]


def test_active_rc_status_line_is_left_alone(tmp_path):
    # #10571: a connected `/rc` status line means no keys at all, no disconnect.
    out, st = _run(tmp_path, active=True)
    assert out == "rc=0 url=https://claude.ai/code/session_OLD1 fail="
    assert st["cmds"] == [] and st.get("enters", 0) == 0 and st["active"] is True


def test_active_rc_dialog_is_dismissed_not_disconnected(tmp_path):
    # Status line not visible: the typed command opens the dialog; Escape keeps RC.
    out, st = _run(tmp_path, active=True, footer=False)
    assert out == "rc=0 url=https://claude.ai/code/session_OLD1 fail="
    assert st["cmds"] == ["/remote-control tm-x"]
    assert st["esc"] is True and st["active"] is True


MENU = "              Resume from a paused PM session - scan ..."


def test_send_cmd_accepts_slash_menu_description(tmp_path):
    out, st = _run(tmp_path, active=False, call='rc_send_cmd "/tm-session-resume"', menu=MENU)
    assert out.startswith("rc=0")
    assert st["enters"] == 1


@pytest.mark.parametrize("late", ["", "    Rename the current conversation"])
def test_send_cmd_fails_when_the_text_stays_in_the_box_after_enter_14264(tmp_path, late):
    call = 'log() { echo "$1"; }; rc_send_cmd "/tm-session-resume"'
    out, st = _run(tmp_path, active=False, call=call, deaf=True, late_menu=late)
    assert "NOT-DELIVERED: /tm-session-resume" in out and "rc=1" in out
    assert st["enters"] == 1


def test_send_cmd_never_submits_a_user_draft(tmp_path):
    out, st = _run(tmp_path, active=False, call='rc_send_cmd "/rename tm-x"', input="my draft")
    assert out.startswith("rc=1")
    assert st.get("enters", 0) == 0 and st.get("cu", 0) == 0
    assert st["input"] == "my draft/rename tm-x"


def test_send_cmd_clears_only_its_own_duplicate(tmp_path):
    out, st = _run(tmp_path, active=False, call='rc_send_cmd "/rename tm-x"', input="/rename tm-x")
    assert out.startswith("rc=1")
    assert st.get("enters", 0) == 0 and st["cu"] == 1 and st["input"] == ""


def _rc_tx(tmp_path, target):
    """Run `_rc_tx send-keys -l hi` with t=target against a fake tmux that logs its argv."""
    bindir = tmp_path / "bin"
    bindir.mkdir()
    log = tmp_path / "tmux.log"
    fake = bindir / "tmux"
    fake.write_text(f'#!/bin/sh\necho "$*" >> "{log}"\n')
    fake.chmod(fake.stat().st_mode | stat.S_IEXEC)
    script = f'. "{LIB}"; t="$1"; _rc_tx send-keys -l hi; echo "rc=$?"'
    env = dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}")
    env.pop("TMUX_SOCKET", None)
    out = subprocess.run(["bash", "-c", script, "rc_tx", target], env=env, capture_output=True,
                         text=True, timeout=20)
    return out.stdout.strip(), log.read_text() if log.exists() else ""


@pytest.mark.parametrize("target", ["tm-x", "tm-x:0", "tm-x:", ""])
def test_rc_tx_refuses_bare_and_session_window_targets(tmp_path, target):
    # #8443: a target tmux could prefix-match is refused with 64 before any tmux call.
    out, calls = _rc_tx(tmp_path, target)
    assert out == "rc=64"
    assert "send-keys" not in calls


@pytest.mark.parametrize("target", ["=tm-x:", "%3"])
def test_rc_tx_passes_exact_targets_through(tmp_path, target):
    out, calls = _rc_tx(tmp_path, target)
    assert out == "rc=0"
    assert calls == f"copy-mode -q -t {target} ; send-keys -t {target} -l hi\n"   # #14264
