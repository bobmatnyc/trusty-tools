"""A stub `tcode serve --stdio` for tc-run's tests (#14140).

Why: the tests run with no docker, ssh or tcode build, but must exercise
the same JSON-RPC exchange the driver has with the real server.
What: line-delimited JSON-RPC 2.0 on stdio with the method and envelope
shapes read from `crates/trusty-code/src/{serve,session,task}/`: `ping`,
`task.run` (returns at once; the run goes on in a thread), `session.attach`
(ring replay, then `session.event` notifications), `session.send`
(`queued` only while a run is live), `session.cancel` (blocks until the run
stops; `cancelled`), `session.status`, `session.get_transcript`. One run's
script: PM delegates to a `micro-` coder, the coder makes one `bash` call
that writes `hello.txt` in the project, then the PM waits in slices,
taking steer input at each turn boundary.
Env: FAKE_TCODE_SLICES, FAKE_TCODE_SLICE_S, FAKE_TCODE_LOG (request log),
FAKE_TCODE_DIE_AFTER_S (exit 3 that long after the first `task.run`: a dropped pipe), TCODE_MOCK_RECORD
(one JSON line per model call, as tcode's mock writes it; steers taken are
user messages of later PM calls), FAKE_TCODE_VERSION (what `--version` prints;
default: this checkout's HEAD, so the driver's build check passes),
FAKE_TCODE_BASH_S (how long the coder's bash runs after `tool_started`),
FAKE_TCODE_CODER_MODES (a JSON list: the `coder_mode` of each `task.run` reply, the last one repeated; `"<missing>"`
leaves the key out, as a tcode from before the field does), FAKE_TCODE_REPLY_S (how long after the run starts its
reply is sent), FAKE_TCODE_NO_REPLY (#14192: a JSON list of the `task.run` numbers, from
1, that start their run but get no reply), FAKE_TCODE_LATE_REPLY (the method whose next request releases such a reply,
followed by a `finished` `session_done`), FAKE_TCODE_IGNORE_TERM (set: SIGTERM does nothing), FAKE_TCODE_REFUSE (a
method answered with a JSON-RPC error, after FAKE_TCODE_REFUSE_AFTER_S), FAKE_TCODE_BAD_LINE (a JSON line that is no JSON-RPC message, written on
`session.send`), FAKE_TCODE_PROJECT (where the edit goes when the node's path does not exist here), FAKE_TCODE_MUTE
(a method that gets no answer and does nothing). The
request log's `ping` line also holds the serve env's `TCODE_MOCK_LLM`, `TCODE_CADENCE_TURNS`, `HOME`
and every `AWS_*` name and value, for the mock-run env tests. Its `user_layer` line holds `$HOME/.claude/CLAUDE.md` as it
is at each `task.run`, when tcode reads it (#14197).
Test: used by `tests.test_flow`.
"""
# #14140: fake node for tests.

import datetime
import json
import os
import signal
import sys
import threading
import time
import uuid
from pathlib import Path

LOCK = threading.Lock()
STATE = {"seq": 0, "ring": [], "attached": False, "status": "created", "run": None,
         "inbox": [], "cancel": False, "turns": [], "session_id": None, "project": None, "steered": []}


def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat().replace("+00:00", "Z")


def write(obj):
    with LOCK:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()


def emit(event):
    with LOCK:
        STATE["seq"] += 1
        env = {"session_id": STATE["session_id"], "seq": STATE["seq"], "at": now(),
               "kind": event["type"], "event": {"session_id": STATE["session_id"], **event}}
        STATE["ring"].append(env)
        live = STATE["attached"]
    if live:
        write({"jsonrpc": "2.0", "method": "session.event", "params": env})


def record(role, model):
    """#14140: one TCODE_MOCK_RECORD line for this call, in tcode's shape."""
    path = os.environ.get("TCODE_MOCK_RECORD")
    if not path:
        return
    messages = [{"role": "user", "content": "task"}]
    if role == "pm":
        messages += [{"role": "user", "content": text} for text in STATE["steered"]]
    line = {"call": len(STATE["turns"]), "agent": role, "model": model, "messages": messages}
    with open(path, "a") as f:
        f.write(json.dumps(line) + "\n")


def call(role, agent, agent_id, model, tokens=(40, 10)):
    record(role, model)
    cid = uuid.uuid4().hex[:8]
    emit({"type": "llm_requested", "agent_name": agent, "agent_id": agent_id, "role": role,
          "call_id": cid, "model": model, "prompt_tokens": "unknown"})
    time.sleep(0.02)
    emit({"type": "llm_responded", "agent_name": agent, "agent_id": agent_id, "role": role,
          "call_id": cid, "model": model, "prompt_tokens": tokens[0], "completion_tokens": tokens[1],
          "cache_read_tokens": 0, "cache_write_tokens": 0, "latency_ms": 20, "result": "ok"})
    STATE["turns"].append({"role": role, "model": model, "text": "", "tool_calls": [],
                           "usage": {"prompt_tokens": tokens[0], "completion_tokens": tokens[1],
                                     "cache_read_tokens": 0, "cache_creation_tokens": 0, "cost_usd": None}})


def boundary():
    """A turn boundary: True when the run must stop for a cancel."""
    with LOCK:
        steer, STATE["inbox"] = STATE["inbox"], []
        cancel = STATE["cancel"]
    STATE["steered"] += steer
    for text in steer:
        emit({"type": "log", "level": "info", "message": f"steer reached request: {text}"})
    return cancel


def run_script(params):
    pm, coder = params["pm_model"], params["model_override"]
    emit({"type": "session_status_changed", "status": "running"})
    call("pm", "pm", "pm-0", pm)
    emit({"type": "agent_spawned", "agent": "python-engineer", "agent_id": "micro-1"})
    call("coder", "python-engineer", "micro-1", coder)
    emit({"type": "tool_started", "agent": "python-engineer", "agent_id": "micro-1", "tool": "bash",
          "call_id": "call-bash", "args_preview": "echo hello > hello.txt"})
    time.sleep(float(os.environ.get("FAKE_TCODE_BASH_S", "0")))
    Path(STATE["project"], "hello.txt").write_text("hello\n")
    emit({"type": "tool_finished", "agent_id": "micro-1", "tool": "bash", "success": True})
    emit({"type": "agent_done", "agent_id": "micro-1"})
    final = os.environ.get("FAKE_TCODE_FINAL", "finished")
    for _ in range(int(os.environ.get("FAKE_TCODE_SLICES", "6"))):
        time.sleep(float(os.environ.get("FAKE_TCODE_SLICE_S", "0.3")))
        if boundary():
            final = "cancelled"
            break
        call("pm", "pm", "pm-0", pm)
    if final == "cancelled":
        emit({"type": "session_cancelled"})
    with LOCK:
        STATE["status"], STATE["run"], STATE["cancel"] = final, None, False
    emit({"type": "session_done", "status": final})


def die_later():
    """FAKE_TCODE_DIE_AFTER_S after the first task.run, not after the start, so a slow boot never races it."""
    die = os.environ.get("FAKE_TCODE_DIE_AFTER_S")
    if not die or STATE.get("dying"):
        return
    STATE["dying"] = True

    def _die():
        time.sleep(float(die))
        sys.stderr.write("fake tcode: connection reset\n")
        sys.stderr.flush()
        os._exit(3)
    threading.Thread(target=_die, daemon=True).start()


def coder_mode():
    """What this `task.run` reply reports; `micro`, as the real daemon does, unless told otherwise."""
    modes = json.loads(os.environ.get("FAKE_TCODE_CODER_MODES", '["micro"]'))
    return modes[min(STATE["runs"], len(modes)) - 1]


def release_late_reply(method):
    """#14192: send a withheld `task.run` reply, and an end that claims success, before `method`'s own answer."""
    if method == os.environ.get("FAKE_TCODE_LATE_REPLY") and STATE.get("withheld"):
        write(STATE.pop("withheld"))
        emit({"type": "session_done", "status": "finished"})


def session():
    return {"id": STATE["session_id"], "task": "t", "agent": "pm", "project": "work",
            "status": STATE["status"], "created_at": now()}


def handle(method, params):
    log = os.environ.get("FAKE_TCODE_LOG")
    if log:
        with open(log, "a") as f:
            f.write(json.dumps({"method": method, "params": params}) + "\n")
    if method == "ping":
        if log:                     # #14140: the env the driver started this serve with
            seen = {k: v for k, v in os.environ.items() if k.startswith("AWS_")}
            with open(log, "a") as f:
                f.write(json.dumps({"method": "serve_env", "params": {
                    "mock_llm": os.environ.get("TCODE_MOCK_LLM"),
                    "cadence_turns": os.environ.get("TCODE_CADENCE_TURNS"), "home": os.environ.get("HOME"),
                    "cwd": os.getcwd(), "aws": seen, "names": sorted(os.environ)}}) + "\n")
        return {"pong": True}
    if method == os.environ.get("FAKE_TCODE_REFUSE"):
        time.sleep(float(os.environ.get("FAKE_TCODE_REFUSE_AFTER_S", "0")))
        raise ValueError(f"{method} refused")
    if method == "task.run":
        if params.get("coder_mode") != "micro" or not params.get("project"):
            raise ValueError("coder_mode micro needs a project")
        if log:
            layer = Path(os.environ.get("HOME", "/nonexistent"), ".claude", "CLAUDE.md")
            with open(log, "a") as f:
                f.write(json.dumps({"method": "user_layer", "params": {"text": layer.read_text() if layer.exists() else None}}) + "\n")
        if params.get("session_id") and params["session_id"] != STATE["session_id"]:
            raise ValueError("session_not_found")
        with LOCK:
            if STATE["run"] is not None:
                raise ValueError("a run is already executing")
            STATE["session_id"] = STATE["session_id"] or str(uuid.uuid4())
            STATE["project"] = os.environ.get("FAKE_TCODE_PROJECT", params["project"])
            STATE["status"] = "running"
            STATE["run"] = threading.Thread(target=run_script, args=(params,), daemon=True)
            STATE["run"].start()
        die_later()
        STATE["runs"] = STATE.get("runs", 0) + 1
        reply = {"session_id": STATE["session_id"], "status": "running", "mode": "daily-driver",
                 "coder_mode": coder_mode(), "binding": {"state": "bound", "root": params["project"]},
                 "result": {"status": "pending"}}
        if reply["coder_mode"] == "<missing>":
            del reply["coder_mode"]
        time.sleep(float(os.environ.get("FAKE_TCODE_REPLY_S", "0")))
        return reply
    if method == "session.attach":
        with LOCK:
            STATE["attached"] = True
            events = list(STATE["ring"])
        return {"session_id": STATE["session_id"], "events": events, "stream_url": "/x"}
    if method == "session.send":
        if os.environ.get("FAKE_TCODE_BAD_LINE"):
            write(json.loads(os.environ["FAKE_TCODE_BAD_LINE"]))
        emit({"type": "session_input", "input": params["input"]})
        with LOCK:
            queued = STATE["run"] is not None
            if queued:
                STATE["inbox"].append(params["input"])
        return {"acknowledged": True, "queued": queued}
    if method == "session.cancel":
        with LOCK:
            run = STATE["run"]
            STATE["cancel"] = run is not None
        if run is not None:
            run.join(timeout=10)
        return session()
    if method == "session.status":
        return session()
    if method == "session.get_transcript":
        return {"session_id": STATE["session_id"], "turns": STATE["turns"],
                "usage": {"prompt_tokens": 0, "completion_tokens": 0}, "cost_usd": None,
                "mode": "daily-driver", "compaction_events": 0}
    raise KeyError(method)


def version():
    """#14140: `tcode --version`'s shape, `tcode <semver> (<sha> <date>)`."""
    text = os.environ.get("FAKE_TCODE_VERSION")
    if text is None:
        import subprocess
        sha = subprocess.run(["git", "-C", str(Path(__file__).resolve().parent), "log", "-1",
                              "--format=%h %cd", "--date=short"], capture_output=True, text=True).stdout.strip()
        text = f"tcode 0.8.5 ({sha})"
    print(text)


def main():
    if "--version" in sys.argv[1:]:
        version()
        return
    if os.environ.get("FAKE_TCODE_IGNORE_TERM"):
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
    for line in sys.stdin:
        if not line.strip():
            continue
        req = json.loads(line)
        if req["method"] == os.environ.get("FAKE_TCODE_MUTE"):
            continue
        try:
            release_late_reply(req["method"])
            result = handle(req["method"], req.get("params") or {})
            answer = {"jsonrpc": "2.0", "id": req["id"], "result": result}
            if req["method"] == "task.run" and STATE["runs"] in json.loads(os.environ.get("FAKE_TCODE_NO_REPLY", "[]")):
                STATE["withheld"] = answer
                continue
            write(answer)
        except (ValueError, KeyError) as exc:
            write({"jsonrpc": "2.0", "id": req["id"], "error": {"code": -32003, "message": str(exc)}})


if __name__ == "__main__":
    main()
