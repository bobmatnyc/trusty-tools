"""perf_health_calls.py: the bounded read-only calls behind perf_health_checks.py (#14231).

Why: one hung daemon must not stop the checks of the other, and a call that
  gives no usable reply must come back as a failure with a reason.
What: `run_calls` runs each call group from the data file in its own thread.
  Each call gets at most `call_timeout_s`, and never more than an equal share of
  the time left for its group, so a late call still runs. Kinds:
    rpc        one JSON-RPC line on a unix socket; only what rpc_allowed lists.
               A trusty CLI is never run: it starts a daemon that is down. A
               connect starts nothing, so a stopped daemon is `unreachable`.
    footprint  pid from launchd, then phys_footprint, which counts compressed
               memory, from footprint(1)
    text_int   argv, stdout is one whole number
  A reason never quotes a daemon's text, which may hold a private path.
Test: scripts/tests/test_perf_health_checks.py
"""

import json
import os
import re
import shutil
import signal
import socket
import subprocess
import threading
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
_LIVE = set()
_LIVE_LOCK = threading.Lock()


def rpc_allowed(method, params):
    """True for the read-only calls. A recall raises the rank of what it returns: not listed."""
    if method == "memory.status":
        return params == {}
    if method == "tools/call":
        return params == {"name": "console_metrics", "arguments": {}}
    if not isinstance(params, dict) or not isinstance(params.get("index_id"), str):
        return False
    if method == "search.index.status":
        return set(params) == {"index_id"}
    body = params.get("body")
    return (method == "search.query" and set(params) == {"index_id", "body"}
            and isinstance(body, dict) and set(body) == {"text", "top_k"}
            and isinstance(body["text"], str) and TYPES["int"](body["top_k"]))


class CallError(Exception):
    """A call gave no usable reply. `code` is the failure class."""

    def __init__(self, code, detail):
        super().__init__(detail)
        self.code, self.detail = code, detail


def _kill_group(proc):
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


def kill_live():
    """Kill every child still running; used when the whole run must stop."""
    with _LIVE_LOCK:
        for proc in list(_LIVE):
            _kill_group(proc)


def data_home():
    override = os.environ.get("TRUSTY_DATA_DIR_OVERRIDE")
    if override:
        return override
    if os.uname().sysname == "Darwin":
        return str(Path.home() / "Library" / "Application Support")
    return os.environ.get("XDG_DATA_HOME") or str(Path.home() / ".local" / "share")


def _expand(text):
    return text.replace("{repo}", str(REPO)).replace("{data_home}", data_home())


def _resolve(name):
    """The program path; launchd's PATH may lack cargo's bin directory."""
    found = shutil.which(name) or shutil.which(name, path=str(Path.home() / ".cargo" / "bin"))
    if not found:
        raise CallError("unreachable", f"{os.path.basename(name)}: program not found")
    return found


def run_program(argv, timeout_s):
    """stdout of argv. The child leads its own group, so a timeout kills all of it."""
    argv = [_expand(a) for a in argv]
    name = os.path.basename(argv[0])
    until = time.monotonic() + timeout_s
    try:
        proc = subprocess.Popen([_resolve(argv[0])] + argv[1:], stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                start_new_session=True)
    except OSError as exc:
        raise CallError("unreachable", f"{name}: cannot start ({type(exc).__name__})")
    with _LIVE_LOCK:
        _LIVE.add(proc)
    try:
        out, _ = proc.communicate(timeout=max(0.01, until - time.monotonic()))
    except subprocess.TimeoutExpired:
        _kill_group(proc)
        try:
            proc.communicate(timeout=1)
        except subprocess.TimeoutExpired:
            pass  # an unkillable child is abandoned; the reason below still stands
        raise CallError("timeout", f"{name}: no reply within {timeout_s:.0f} s")
    finally:
        with _LIVE_LOCK:
            _LIVE.discard(proc)
    if proc.returncode != 0:
        raise CallError("call-failed", f"{name}: exit {proc.returncode}")
    return out.decode("utf-8", "replace")


def _json_object(text, name):
    try:
        reply = json.loads(text)
    except ValueError:
        raise CallError("malformed", f"{name}: reply is not JSON")
    if not isinstance(reply, dict):
        raise CallError("malformed", f"{name}: reply is not an object")
    return reply


def _rpc(call, timeout_s):
    method = call["method"]
    request = {"jsonrpc": "2.0", "id": 1, "method": method, "params": call.get("params", {})}
    until = time.monotonic() + timeout_s
    chunks = b""
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            sock.settimeout(timeout_s)
            sock.connect(_expand(call["socket"]))
            sock.sendall(json.dumps(request).encode() + b"\n")
            while b"\n" not in chunks:
                left = until - time.monotonic()
                if left <= 0:
                    raise socket.timeout()
                sock.settimeout(left)
                part = sock.recv(65536)
                if not part:
                    break
                chunks += part
    except socket.timeout:
        raise CallError("timeout", f"{method}: no reply within {timeout_s:.0f} s")
    except OSError as exc:
        raise CallError("unreachable", f"{method}: socket error ({type(exc).__name__})")
    if not chunks.strip():
        raise CallError("unreachable", f"{method}: connection closed with no reply")
    reply = _json_object(chunks.split(b"\n", 1)[0].decode("utf-8", "replace"), method)
    if "error" in reply:
        number = dig(reply, "error.code")
        raise CallError("call-failed", f"{method}: daemon returned error "
                        f"{number if isinstance(number, int) else '(no code)'}")
    result = reply.get("result")
    if not isinstance(result, dict):
        raise CallError("malformed", f"{method}: result is not an object")
    if method != "tools/call":
        return result
    # A tool's own reply is JSON text in the MCP envelope (trusty-memory transport/rpc.rs).
    try:
        text = result["content"][0]["text"]
    except (KeyError, IndexError, TypeError):
        text = None
    if not isinstance(text, str):
        raise CallError("malformed", f"{method}: no text in the tool reply")
    return _json_object(text, method)


def _footprint(call, timeout_s):
    until = time.monotonic() + timeout_s
    listing = run_program(call.get("pid_argv") or ["launchctl", "list", call["label"]], timeout_s)
    pid = re.search(r'"PID"\s*=\s*(\d+);', listing)
    if not pid:
        raise CallError("unreachable", f"{call['label']}: launchd shows no running process")
    argv = call.get("argv") or ["footprint", "-f", "bytes", "--noCategories", "-p"]
    text = run_program(argv + [pid.group(1)], max(0.01, until - time.monotonic()))
    size = re.search(r"^\s*phys_footprint:\s*(\d+) B\s*$", text, re.M)
    if not size or int(size.group(1)) == 0:
        raise CallError("malformed", "footprint: no phys_footprint figure")
    return {"bytes": int(size.group(1))}


def _text_int(call, timeout_s):
    text = run_program(call["argv"], timeout_s).strip()
    if not re.fullmatch(r"\d+", text):
        raise CallError("malformed", f"{call['id']}: output is not a whole number")
    return {"value": int(text)}


def dig(obj, path):
    """The value at a dotted path, or None."""
    for part in path.split("."):
        obj = obj.get(part) if isinstance(obj, dict) else None
    return obj


TYPES = {
    "int": lambda v: isinstance(v, int) and not isinstance(v, bool) and v >= 0,
    "bool": lambda v: isinstance(v, bool),
    "text": lambda v: isinstance(v, str) and bool(v),
    "object": lambda v: isinstance(v, dict),
    "rows": lambda v: isinstance(v, list) and all(isinstance(r, dict) for r in v),
}
KINDS = {
    "rpc": _rpc,
    "footprint": _footprint,
    "text_int": _text_int,
}


def read_load():
    """[L1, L5, L15], or None when the host does not say."""
    try:
        return [round(v, 2) for v in os.getloadavg()]
    except OSError:
        return None


def _run_one(call, timeout_s, load_fn):
    """One result: ok, data, code, detail, seconds, and the load at its start."""
    result = {"ok": False, "data": None, "code": "", "detail": "", "load": load_fn()}
    begun = time.monotonic()
    try:
        data = KINDS[call["kind"]](call, timeout_s)
        for path, kind in call.get("require", {}).items():
            if not TYPES[kind](dig(data, path)):
                raise CallError("malformed", f"{call['id']}: field {path} is absent or not {kind}")
        result.update(ok=True, data=data)
    except CallError as exc:
        result.update(code=exc.code, detail=exc.detail)
    except Exception as exc:  # any other fault is this call's failure, not the run's
        result.update(code="call-failed", detail=f"{call['id']}: {type(exc).__name__}")
    result["seconds"] = round(time.monotonic() - begun, 3)
    return result


def run_calls(calls, call_timeout_s, deadline, load_fn=read_load):
    """Results by call id. Returns by `deadline` (monotonic) plus one second."""
    groups, results = {}, {}
    for call in calls:
        groups.setdefault(call["group"], []).append(call)

    def work(members):
        for done, call in enumerate(members):
            share = (deadline - time.monotonic()) / (len(members) - done)
            results[call["id"]] = _run_one(call, max(0.01, min(call_timeout_s, share)), load_fn)

    threads = [threading.Thread(target=work, args=(m,), daemon=True) for m in groups.values()]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(max(0.0, deadline + 1 - time.monotonic()))
    missing = {"ok": False, "data": None, "code": "timeout", "load": load_fn(), "seconds": None}
    return {c["id"]: results.get(c["id"]) or dict(missing, detail=f"{c['id']}: did not finish")
            for c in calls}
