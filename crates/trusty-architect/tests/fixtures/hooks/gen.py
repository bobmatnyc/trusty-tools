"""Records the per-turn hook goldens for tests/hooks_parity.rs (#12291 W3c-1).

Run: python3 -I gen.py <architect checkout> <freeze sha> > golden.json
Exports scripts/ at the freeze commit (freeze_source.py) and runs the frozen dash-footer-stop.py and
ilio-start.py as subprocesses on synthetic worlds under one temp dir written as <W>: a hook payload on stdin,
a transcript, a dashboard store and an environment. Each case records its inputs and the stdout and exit
code. The script directory's parent (the frozen REPO) is written as <REPO>, and the script's owner chat prefix\n(`CHAT` without its trailing space) as <CHAT>. Every id and text is made up.
"""
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
REPO = os.path.dirname(SRC)
# The owner's chat prefix is read from the frozen script, never written here; fixtures carry <CHAT>.
_spec = importlib.util.spec_from_file_location("dash_footer_stop", os.path.join(SRC, "dash-footer-stop.py"))
_mod = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_mod)
CHAT = _mod.CHAT.rstrip()

FOOTER = "Dashboard: [local](http://127.0.0.1:7890/) — 1 decisions, 0 blockers"
IL = "```il\ngoal: aq-G01\ntask: aq-T01\ndone: free: x\npct: 5\nnext: y\n```"
D01 = json.dumps({"kind": "question", "status": "open", "version": 1})
STORE = {"store/items/D01.json": D01}
BIG = dict(STORE, **{
    "store/items/D02.json": json.dumps({"kind": "question", "status": "open", "version": 1}),
    "store/items/B01.json": json.dumps({"kind": "blocker", "status": "open", "version": 1}),
    "store/items/D03.json": json.dumps({"kind": "question", "status": "done", "version": 1}),
})


def j(*recs):
    return "".join(json.dumps(r) + "\n" for r in recs)


def u(content, **kw):
    return {"type": "user", "message": {"role": "user", "content": content}, **kw}


def a(content):
    return {"type": "assistant", "message": {"role": "assistant", "content": content}}


def t(s):
    return [{"type": "text", "text": s}]


def stop(**kw):
    return json.dumps({"transcript_path": "<W>/t.jsonl", **kw})


HI = u("hi")
FOOTER_CASES = [
    ("footer-present", stop(), j(HI, a(t("done\n" + FOOTER))), STORE, {}),
    ("footer-absent", stop(), j(HI, a(t("done"))), STORE, {}),
    ("footer-absent-blockers", stop(), j(HI, a(t("done"))), BIG, {}),
    ("stop-hook-active", stop(stop_hook_active=True), j(HI, a(t("done"))), STORE, {}),
    ("stop-hook-active-falsy", stop(stop_hook_active=0), j(HI, a(t("done"))), STORE, {}),
    ("subagent", stop(agent_id="a1"), j(HI, a(t("done"))), STORE, {}),
    ("subagent-empty-id", stop(agent_id=""), j(HI, a(t("done"))), STORE, {}),
    ("sdk-cli", stop(), j(HI, a(t("done"))), STORE, {"CLAUDE_CODE_ENTRYPOINT": "sdk-cli"}),
    ("unattended", stop(), j(HI, a(t("done"))), STORE, {"CLAUDE_CODE_SESSION_ATTENDED": "0"}),
    ("attended", stop(), j(HI, a(t("done"))), STORE, {"CLAUDE_CODE_SESSION_ATTENDED": "1"}),
    ("missing-transcript", json.dumps({"transcript_path": "<W>/none.jsonl"}), None, STORE, {}),
    ("tool-only-last", stop(), j(HI, a(t("earlier")), a([{"type": "tool_use", "id": "x", "name": "Bash", "input": {}}])),
     STORE, {}),
    ("no-assistant", stop(), j(HI), STORE, {}),
    ("whitespace-reply", stop(), j(HI, a(t(" \n\t"))), STORE, {}),
    ("store-absent", stop(), j(HI, a(t("done"))), {}, {}),
    ("chat-reply", stop(), j(u("<CHAT> main 21:10Z] status?"), a(t("checking")),
                              u([{"type": "tool_result", "tool_use_id": "x", "content": "ok"}]),
                              u("<task-notification><summary>done</summary></task-notification>"),
                              u("<system-reminder>r</system-reminder>", isMeta=True), a(t("all green"))), STORE, {}),
    ("chat-queued", stop(), j(u("owner in the pane"), a(t("working")),
                               {"type": "attachment", "attachment": {"type": "queued_command",
                                                                     "prompt": "<CHAT> D0f 21:11Z] and D0f?"}},
                               a(t("D0f is open"))), STORE, {}),
    ("chat-then-pane", stop(), j(u("<CHAT> main 21:10Z] status?"), a(t("fine")),
                                  u([{"type": "text", "text": "and now from the terminal"}]), a(t("done"))), STORE, {}),
    ("chat-after-reminder", stop(), j(u("<system-reminder>x\ny</system-reminder>\n <CHAT> main 09:00Z] hi"),
                                       a(t("ok"))), STORE, {}),
    ("chat-meta-ignored", stop(), j(u("pane prompt"), u("<CHAT> main 09:00Z] hi", isMeta=True), a(t("ok"))),
     STORE, {}),
    ("chat-blocks-joined", stop(), j(u([{"type": "text", "text": "<CHAT>"}, {"type": "text", "text": " x"}]),
                                      a(t("ok"))), STORE, {}),
    ("chat-other-attachment", stop(), j(u("<CHAT> main 09:00Z] hi"),
                                         {"type": "attachment", "attachment": {"type": "file", "prompt": "pane"}},
                                         {"type": "attachment", "attachment": "not a dict"}, a(t("ok"))), STORE, {}),
    ("stale-counts", stop(), j(HI, a(t("done\nDashboard: [local](http://127.0.0.1:7890/) — 7 decisions, 7 blockers"))),
     STORE, {}),
    ("marker-mid-line", stop(), j(HI, a(t("see Dashboard: [local](x) — 1 decisions, 0 blockers trailing  "))), STORE, {}),
    ("marker-no-dash", stop(), j(HI, a(t("Dashboard: [local](x) 1 decisions"))), STORE, {}),
    ("pure-il", stop(), j(HI, a(t(IL + "\n"))), STORE, {}),
    ("il-mid-text", stop(), j(HI, a(t("Example:\n" + IL + "\nThat is the format."))), STORE, {}),
    ("il-unclosed", stop(), j(HI, a(t("Reply text.\n```il\ngoal: aq-G01\n"))), STORE, {}),
    ("il-tab-pad", stop(), j(HI, a(t("prose\n```il \t\ntask: x\n```  \n"))), STORE, {}),
    ("il-no-newline", stop(), j(HI, a(t("prose\n```il task: x\n```"))), STORE, {}),
    ("content-string", stop(), j(HI, a("plain string reply")), STORE, {}),
    ("content-dict", stop(), j(HI, a({"text": "x"})), STORE, {}),
    ("content-int", stop(), j(HI, a(5)), STORE, {}),
    ("content-zero", stop(), j(HI, a(0)), STORE, {}),
    ("text-not-str", stop(), j(HI, a([{"type": "text", "text": 5}])), STORE, {}),
    ("text-missing", stop(), j(HI, a([{"type": "text"}, {"type": "text", "text": "y"}])), STORE, {}),
    ("assistant-msg-not-dict", stop(), j(HI, a(t("done")), {"type": "assistant", "message": "x"}), STORE, {}),
    ("bad-line", stop(), j(HI, a(t("done"))) + "not json\n", STORE, {}),
    ("list-line", stop(), j(HI, a(t("done"))) + "[1]\n", STORE, {}),
    ("blank-lines", stop(), "\n" + j(HI) + "  \n\x0c\n" + j(a(t("done"))), STORE, {}),
    ("crlf", stop(), j(HI, a(t("done"))).replace("\n", "\r\n"), STORE, {}),
    ("prompt-msg-not-dict", stop(), j({"type": "user", "message": ["x"]}, a(t("done"))), STORE, {}),
    ("prompt-msg-falsy", stop(), j({"type": "user", "message": ""}, a(t("done"))), STORE, {}),
    ("prompt-text-not-str", stop(), j(u([{"type": "text", "text": None}]), a(t("done"))), STORE, {}),
    ("non-ascii", stop(), j(HI, a(t("café ✓ 😀"))), STORE, {}),
    ("tailnet", stop(), j(HI, a(t("done"))), STORE, {"DASHBOARD_TAILNET_URL": "http://tail.example:7890/"}),
    ("stdin-empty", "", None, STORE, {}),
    ("stdin-bad", "{nope", None, STORE, {}),
    ("stdin-list", "[1, 2]", None, STORE, {}),
    ("stdin-no-path", json.dumps({"session_id": "s"}), None, STORE, {}),
    ("stdin-path-null", json.dumps({"transcript_path": None}), None, STORE, {}),
    ("transcript-bad-utf8", stop(), None, STORE, {}),
]

START_CASES = [
    ("start-empty", "", {}),
    ("start-object", "{}", {}),
    ("start-session", json.dumps({"hook_event_name": "SessionStart", "session_id": "s"}), {}),
    ("start-null-event", json.dumps({"hook_event_name": None}), {}),
    ("start-other-event", json.dumps({"hook_event_name": "Stop"}), {}),
    ("start-subagent", json.dumps({"agent_id": "a1"}), {}),
    ("start-project", "{}", {"ILIO_PROJECT": "<W>/pm-ledger"}),
    ("start-project-empty", "{}", {"ILIO_PROJECT": ""}),
    ("start-project-non-ascii", "{}", {"ILIO_PROJECT": "<W>/café"}),
    ("start-bad-json", "{nope", {}),
    ("start-whitespace", "  ", {}),
    ("start-list", "[]", {}),
]


def env_for(w, extra):
    e = {"PATH": "/usr/bin:/bin", "HOME": os.path.join(w, "home")}
    e.update({k: v.replace("<W>", w) for k, v in extra.items()})
    return e


def run(script, w, stdin, env):
    p = subprocess.run([sys.executable, "-I", os.path.join(SRC, script)], input=stdin.replace("<W>", w).encode(),
                       capture_output=True, env=env, cwd=w)
    out = p.stdout.decode().replace(w, "<W>").replace(REPO, "<REPO>").replace(CHAT, "<CHAT>")
    return out, p.returncode


def main():
    footer_cases, start_cases = [], []
    for name, stdin, transcript, files, env in FOOTER_CASES:
        w = tempfile.mkdtemp()
        for rel, text in files.items():
            os.makedirs(os.path.dirname(os.path.join(w, rel)), exist_ok=True)
            with open(os.path.join(w, rel), "w") as f:
                f.write(text)
        if transcript is not None:
            with open(os.path.join(w, "t.jsonl"), "w", newline="") as f:
                f.write(transcript.replace("<CHAT>", CHAT))
        if name == "transcript-bad-utf8":
            with open(os.path.join(w, "t.jsonl"), "wb") as f:
                f.write(j(HI).encode() + b"\xff\xfe\n" + j(a(t("done"))).encode())
        e = dict({"DASHBOARD_ROOT": "<W>/store"}, **env)
        out, code = run("dash-footer-stop.py", w, stdin, env_for(w, e))
        footer_cases.append({"name": name, "stdin": stdin, "transcript": transcript, "files": files, "env": e,
                             "stdout": out, "exit": code})
        shutil.rmtree(w)
    for name, stdin, env in START_CASES:
        w = tempfile.mkdtemp()
        out, code = run("ilio-start.py", w, stdin, env_for(w, env))
        start_cases.append({"name": name, "stdin": stdin, "env": env, "stdout": out, "exit": code})
        shutil.rmtree(w)
    ran = ["dash-footer-stop.py", "ilio-start.py", "ilio.py", "dashboard-db.py", "dashboard_store.py",
           "dashboard_derive.py", "architect_config.py"]
    source = freeze_source.source(CHECKOUT, FREEZE, ran, SRC)
    json.dump({"source": source, "footer": footer_cases, "start": start_cases}, sys.stdout, indent=1,
              ensure_ascii=False)
    sys.stdout.write("\n")


main()
