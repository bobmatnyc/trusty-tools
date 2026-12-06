"""Local stdio MCP router for the Architect communication API."""
import json
import os
from pathlib import Path
import socket
import stat
import subprocess
import sys

VERSION = "2025-06-18"
TOOLS = json.loads(Path(__file__).with_name("tools.json").read_text())
NAMES = {tool["name"] for tool in TOOLS}
INIT = {"protocolVersion": VERSION, "capabilities": {},
        "clientInfo": {"name": "architect-communication", "version": "0.1.0"}}


def request(method, params=None, rid=None):
    msg = {"jsonrpc": "2.0", "method": method, "params": params or {}}
    if rid is not None:
        msg["id"] = rid
    return msg


def encode(msg):
    return (json.dumps(msg) + "\n").encode()


def result(msg, rid):
    if msg.get("id") != rid or "result" not in msg:
        raise ValueError("Unexpected reply from Architect MCP endpoint")
    return msg["result"]


def socket_call(path, method, params, timeout):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(1)
        client.connect(str(path))
        with client.makefile("rb") as reader:
            client.sendall(encode(request("initialize", INIT, 1)))
            result(json.loads(reader.readline(1024 * 1024)), 1)
            client.sendall(encode(request("notifications/initialized")))
            client.settimeout(timeout)
            client.sendall(encode(request(method, params, 2)))
            while line := reader.readline(1024 * 1024):
                msg = json.loads(line)
                if "id" in msg:
                    return result(msg, 2)
            raise ValueError("Architect socket closed before replying")


def fleet():
    report = subprocess.run(["tm", "fleet", "status", "--json"], capture_output=True,
                            check=True, timeout=8, text=True)
    data = json.loads(report.stdout)
    checks = {row["name"] for row in data["checks"] if row["ok"] is True}
    if {"allowlist", "profile", "session", "launch_stamp"} <= checks and data["binding"]["ok"] is True:
        root = Path(data["dir"])
        if root.is_absolute() and (root / "scripts/architect-mcp.py").is_file():
            return root
    return None


def discover():
    endpoints = {}
    notes = []
    try:
        root = fleet()
        if root:
            endpoints["fleet:" + str(root)] = root
        else:
            notes.append("No bound fleet supervisor with the Architect MCP entry point.")
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as exc:
        notes.append("Fleet discovery unavailable (" + type(exc).__name__ + ").")
    directory = Path(os.environ.get("XDG_RUNTIME_DIR") or Path.home() / ".local/run") / "architect-communication"
    if directory.exists():
        info = directory.lstat()
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
            notes.append("Socket directory must be owned by you with mode 0700.")
            return endpoints, notes
        for path in sorted(directory.glob("*.sock")):
            try:
                info = path.lstat()
                if not stat.S_ISSOCK(info.st_mode) or info.st_uid != os.getuid():
                    continue
                available = socket_call(path, "tools/list", {}, 1)
                if NAMES <= {t["name"] for t in available["tools"]}:
                    endpoints["socket:" + path.stem] = path
            except (OSError, ValueError, KeyError, TypeError):
                continue
    return endpoints, notes


def content(message, error=False):
    return {"content": [{"type": "text", "text": message}], "isError": error}


def call(name, arguments):
    endpoints, notes = discover()
    if name == "architect_discover":
        return content(json.dumps({"instances": list(endpoints), "notes": notes}))
    if name not in NAMES:
        raise ValueError("Unknown tool")
    args = dict(arguments)
    instance = args.pop("instance", None)
    if instance is None and len(endpoints) == 1:
        instance = next(iter(endpoints))
    if instance not in endpoints:
        return content("Select a live instance with architect_discover. " + " ".join(notes), True)
    path = endpoints[instance]
    params = {"name": name, "arguments": args}
    if instance.startswith("socket:"):
        return socket_call(path, "tools/call", params, 135)
    messages = [request("initialize", INIT, 1), request("notifications/initialized"),
                request("tools/call", params, 2)]
    env = os.environ.copy()
    for key in ("ARCHITECT_INBOX_DIR", "SUPERVISOR_INBOX_DIR"):
        env.pop(key, None)
    child = subprocess.run([sys.executable, "-E", str(path / "scripts/architect-mcp.py"), "serve"],
                           cwd=path, env=env, input=b"".join(map(encode, messages)),
                           capture_output=True, check=True, timeout=135)
    replies = [json.loads(line) for line in child.stdout.splitlines()]
    result(replies[0], 1)
    return result(replies[-1], 2)


def handle(msg):
    method = msg["method"]
    if method == "initialize":
        return {"protocolVersion": VERSION, "capabilities": {"tools": {}},
                "serverInfo": {"name": "architect-communication", "version": "0.1.0"}}
    if method == "ping":
        return {}
    if method == "tools/list":
        return {"tools": [*TOOLS, {"name": "architect_discover",
                "description": "List live local Architect instance IDs and discovery diagnostics.",
                "inputSchema": {"type": "object", "properties": {}}}]}
    if method == "tools/call":
        try:
            params = msg["params"]
            return call(params["name"], params.get("arguments", {}))
        except (OSError, ValueError, KeyError, IndexError, TypeError, subprocess.SubprocessError) as exc:
            return content(f"Local call failed ({type(exc).__name__}). Delivery may be unknown; check before resending.", True)
    raise LookupError()


def serve():
    for line in sys.stdin:
        reply = {"jsonrpc": "2.0", "id": None}
        try:
            msg = json.loads(line)
            if not isinstance(msg, dict) or msg.get("jsonrpc") != "2.0" or not isinstance(msg.get("method"), str):
                raise ValueError()
            if "id" not in msg:
                continue
            reply["id"] = msg["id"]
            reply["result"] = handle(msg)
        except json.JSONDecodeError:
            reply["error"] = {"code": -32700, "message": "Parse error"}
        except ValueError:
            reply["error"] = {"code": -32600, "message": "Invalid request"}
        except LookupError:
            reply["error"] = {"code": -32601, "message": "Method not found"}
        print(json.dumps(reply), flush=True)


if __name__ == "__main__":
    serve()
