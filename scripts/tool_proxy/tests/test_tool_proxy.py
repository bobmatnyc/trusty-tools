"""Tests for scripts/tool_proxy, the Arm B proxy MCP server (#13697).

Every test runs the proxy as a real stdio subprocess against stub_upstream.py
servers in this directory; no real trusty server and no agent runner starts.
Run: python3 -m unittest discover -s scripts/tool_proxy/tests -v
"""

from __future__ import annotations

import ast
import importlib.util
import json
import os
import queue
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
PKG = HERE.parent
PROXY = PKG / "tool_proxy.py"
STUB = HERE / "stub_upstream.py"
sys.path.insert(0, str(PKG))

import proxy_policy  # noqa: E402

_spec = importlib.util.spec_from_file_location("stub_upstream", STUB)
stub = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(stub)

FIVE = {"tool_index", "tool_describe", "tool_load", "tool_check", "tool_call"}
POLICY = '[tools]\nallow = ["alpha__*", "beta__*"]\ndeny = ["beta__secret"]\n'
WAIT = 20.0


def dumps(obj: object) -> str:
    return json.dumps(obj, separators=(",", ":"), ensure_ascii=False)


def stub_entry(name: str, *extra: str) -> dict[str, Any]:
    return {"command": sys.executable, "args": [str(STUB), "--name", name, *extra]}


class Proxy:
    """One proxy subprocess with a line-oriented JSON-RPC client."""

    def __init__(
        self,
        tmp: str,
        servers: dict[str, Any] | None = None,
        policy: str | None = POLICY,
        extra: tuple[str, ...] = (),
        env: dict[str, str] | None = None,
        metrics: bool = True,
    ) -> None:
        self.dir = Path(tmp)
        cfg = self.dir / "servers.json"
        cfg.write_text(
            json.dumps({"mcpServers": servers or {"alpha": stub_entry("alpha"), "beta": stub_entry("beta")}})
        )
        self.policy = self.dir / "policy.toml"
        args = [sys.executable, str(PROXY), "--servers", str(cfg), "--run-label", "t", *extra]
        if policy is not None:
            self.policy.write_text(policy)
            args += ["--policy", str(self.policy)]
        self.metrics_dir = self.dir / "metrics"
        if metrics:
            args += ["--metrics-dir", str(self.metrics_dir)]
        self.stderr = open(self.dir / "stderr.log", "wb")
        self.proc = subprocess.Popen(
            args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.stderr, env={**os.environ, **(env or {})}
        )
        self.replies: dict[Any, queue.Queue[tuple[dict[str, Any], bytes]]] = {}
        self.notifications: list[dict[str, Any]] = []
        self.sent: dict[int, bytes] = {}
        self._lock = threading.Lock()
        self._next = 0
        threading.Thread(target=self._read, daemon=True).start()

    def _slot(self, rid: Any) -> queue.Queue[tuple[dict[str, Any], bytes]]:
        with self._lock:
            return self.replies.setdefault(rid, queue.Queue())

    def _read(self) -> None:
        assert self.proc.stdout is not None
        for raw in self.proc.stdout:
            msg = json.loads(raw)
            if "id" in msg:
                self._slot(msg["id"]).put((msg, raw.rstrip(b"\n")))
            else:
                self.notifications.append(msg)

    def rpc(self, method: str, params: dict[str, Any] | None = None) -> tuple[dict[str, Any], bytes]:
        """Send one request; return (response, raw response line)."""
        with self._lock:
            self._next += 1
            rid = self._next
        line = dumps({"jsonrpc": "2.0", "id": rid, "method": method, "params": params or {}}).encode()
        self.sent[rid] = line
        assert self.proc.stdin is not None
        self.proc.stdin.write(line + b"\n")
        self.proc.stdin.flush()
        return self._slot(rid).get(timeout=WAIT)

    def call(self, tool: str, **arguments: Any) -> dict[str, Any]:
        msg, _ = self.rpc("tools/call", {"name": tool, "arguments": arguments})
        return msg

    def payload(self, tool: str, **arguments: Any) -> tuple[bool, dict[str, Any]]:
        """(isError, parsed JSON text) of one proxy tool result."""
        result = self.call(tool, **arguments)["result"]
        return result["isError"], json.loads(result["content"][0]["text"])

    def close(self) -> int:
        if self.proc.stdin and not self.proc.stdin.closed:
            self.proc.stdin.close()
        code = self.proc.wait(timeout=WAIT)
        self.stderr.close()
        return code

    def metrics(self) -> list[dict[str, Any]]:
        path = self.metrics_dir / "tool-proxy-t.jsonl"
        return [json.loads(x) for x in path.read_text().splitlines()]


class Base(unittest.TestCase):
    proxy_kwargs: dict[str, Any] = {}

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.p = self.start(**self.proxy_kwargs)

    def start(self, **kwargs: Any) -> Proxy:
        return Proxy(self._tmp.name, **kwargs)

    def tearDown(self) -> None:
        self.p.close()
        self._tmp.cleanup()


class ListTests(Base):
    def test_tools_list_returns_exactly_five_tools(self) -> None:
        self.p.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}})
        msg, raw = self.p.rpc("tools/list")
        tools = msg["result"]["tools"]
        self.assertEqual({t["name"] for t in tools}, FIVE)
        self.assertEqual(len(tools), 5)
        # Measured, not estimated: printed for the study's size table.
        print(
            f"\nMEASURED tools/list: tools array {len(dumps(tools).encode())} B compact; response line {len(raw)} B",
            file=sys.stderr,
        )


class IndexTests(Base):
    def test_tool_index_lists_every_upstream_tool_with_one_short_line(self) -> None:
        msg = self.p.call("tool_index")
        text = msg["result"]["content"][0]["text"]
        entries = json.loads(text)["tools"]
        expected = [f"{s}__{t['name']}" for s in ("alpha", "beta") for t in stub.TOOLS[s]]
        self.assertEqual([e["id"] for e in entries], expected)  # all pages, one entry each
        self.assertTrue(all(set(e) == {"id", "line"} and len(e["line"]) <= 100 for e in entries))
        lines = {e["id"]: e["line"] for e in entries}
        self.assertEqual(lines["alpha__echo"], "Echo the arguments back.")
        self.assertEqual(len(lines["alpha__long_desc"]), 100)
        for schema_word in ("inputSchema", "properties", "required"):
            self.assertNotIn(schema_word, text)
        print(
            f"\nMEASURED tool_index against the stub ({len(entries)} tools): text {len(text.encode())} B; "
            f"result {len(dumps(msg['result']).encode())} B",
            file=sys.stderr,
        )

    def test_tool_index_server_filter(self) -> None:
        _, body = self.p.payload("tool_index", server="beta")
        self.assertEqual([e["id"] for e in body["tools"]], ["beta__echo", "beta__secret"])
        is_error, body = self.p.payload("tool_index", server="nope")
        self.assertTrue(is_error)
        self.assertEqual(body["code"], "bad_arguments")


class PartialTests(Base):
    proxy_kwargs = {"servers": {"alpha": stub_entry("alpha"), "gamma": stub_entry("alpha", "--crash")}}

    def test_crashed_upstream_is_listed_as_unavailable(self) -> None:
        is_error, body = self.p.payload("tool_index")
        self.assertFalse(is_error)
        self.assertTrue(body["partial"])
        self.assertEqual([u["server"] for u in body["unavailable"]], ["gamma"])
        self.assertEqual(body["unavailable"][0]["code"], "backend_unavailable")
        self.assertIn("alpha__echo", [e["id"] for e in body["tools"]])
        is_error, body = self.p.payload("tool_describe", id="gamma__echo")
        self.assertEqual((is_error, body["code"]), (True, "backend_unavailable"))


class StartFailureTests(Base):
    # #13697: a bad env key makes Popen raise ValueError, a start failure that is not an OSError.
    proxy_kwargs = {"servers": {"alpha": stub_entry("alpha"), "delta": {**stub_entry("beta"), "env": {"BAD=KEY": "x"}}}}

    def test_non_oserror_start_failure_is_listed_as_unavailable(self) -> None:
        is_error, body = self.p.payload("tool_index")
        self.assertFalse(is_error)
        self.assertEqual(([u["server"] for u in body.get("unavailable", [])], body.get("partial")), (["delta"], True))
        self.assertEqual(body["unavailable"][0]["code"], "backend_unavailable")
        is_error, body = self.p.payload("tool_describe", id="delta__echo")
        self.assertEqual((is_error, body["code"]), (True, "backend_unavailable"))
        self.assertIn("upstream delta:", (self.p.dir / "stderr.log").read_text())


class DescribeTests(Base):
    def test_tool_describe_returns_upstream_definition_verbatim(self) -> None:
        for server, tool in (("alpha", stub.TOOLS["alpha"][4]), ("beta", stub.TOOLS["beta"][0])):
            result = self.p.call("tool_describe", id=f"{server}__{tool['name']}")["result"]
            text = result["content"][0]["text"]
            self.assertFalse(result["isError"])
            self.assertEqual(json.loads(text)["tool"], tool)
            self.assertIn(dumps(tool), text)  # the bytes the stub wrote, unchanged

    def test_tool_describe_unknown_id_is_error(self) -> None:
        for bad in ("alpha__nope", "nosuch__echo", "echo"):
            is_error, body = self.p.payload("tool_describe", id=bad)
            self.assertTrue(is_error, bad)
            self.assertEqual(body["code"], "unknown_tool")


class CallTests(Base):
    def _load(self, *ids: str) -> None:
        for tool_id in ids:
            is_error, body = self.p.payload("tool_load", id=tool_id, reason="test")
            self.assertFalse(is_error, body)

    def test_tool_call_forwards_to_owning_server_unchanged(self) -> None:
        self._load("alpha__echo", "beta__echo")
        for server in ("alpha", "beta"):
            args = {"text": f"hi {server} é"}
            result = self.p.call("tool_call", id=f"{server}__echo", arguments=args)["result"]
            body = {"server": server, "tool": "echo", "arguments": args}
            self.assertEqual(
                result, {"content": [{"type": "text", "text": json.dumps(body, ensure_ascii=False)}], "isError": False}
            )

    def test_upstream_error_result_and_rpc_error_pass_through(self) -> None:
        self._load("alpha__fail", "alpha__rpc_error")
        result = self.p.call("tool_call", id="alpha__fail", arguments={})["result"]
        self.assertTrue(result["isError"])
        self.assertEqual(json.loads(result["content"][0]["text"])["server"], "alpha")
        msg = self.p.call("tool_call", id="alpha__rpc_error", arguments={})
        self.assertNotIn("result", msg)
        self.assertEqual(msg["error"], {"code": -32000, "message": "stub rpc failure"})

    def test_bad_arguments_is_an_error(self) -> None:
        self._load("alpha__echo")
        msg, _ = self.p.rpc("tools/call", {"name": "tool_call", "arguments": {"id": "alpha__echo", "arguments": [1]}})
        self.assertEqual(json.loads(msg["result"]["content"][0]["text"])["code"], "bad_arguments")


class TimeoutTests(Base):
    proxy_kwargs = {"extra": ("--call-timeout", "0.5")}

    def test_slow_upstream_is_backend_timeout(self) -> None:
        self.p.payload("tool_load", id="alpha__slow", reason="test")
        is_error, body = self.p.payload("tool_call", id="alpha__slow", arguments={})
        self.assertEqual((is_error, body["code"]), (True, "backend_timeout"))


class LoadTests(Base):
    def test_runner_that_lists_once_can_call_after_load(self) -> None:
        self.p.rpc("initialize", {"protocolVersion": "2024-11-05", "capabilities": {}})
        listed, _ = self.p.rpc("tools/list")  # the only tools/list a once-listing runner makes
        is_error, body = self.p.payload("tool_call", id="alpha__echo", arguments={})
        self.assertEqual((is_error, body["code"]), (True, "not_loaded"))
        is_error, body = self.p.payload("tool_load", id="alpha__echo", reason="echo a word")
        self.assertFalse(is_error)
        self.assertEqual((body["decision"], body["tool"]), ("allow", stub.TOOLS["alpha"][0]))
        result = self.p.call("tool_call", id="alpha__echo", arguments={"text": "x"})["result"]
        self.assertFalse(result["isError"])
        self.assertEqual(json.loads(result["content"][0]["text"])["arguments"], {"text": "x"})
        self.assertEqual(self.p.notifications, [])  # no list_changed: the tool list never moved
        self.assertEqual(self.p.rpc("tools/list")[0]["result"], listed["result"])


class DenyTests(Base):
    def assert_all_four_refuse(self, tool_id: str, code: str) -> None:
        self.p.payload("tool_load", id="alpha__echo", reason="pre-load")  # tool_call must still be refused
        for tool in ("tool_check", "tool_describe", "tool_load", "tool_call"):
            args: dict[str, Any] = {"id": tool_id, "reason": "r"} if tool == "tool_load" else {"id": tool_id}
            if tool == "tool_call":
                args = {"id": tool_id, "arguments": {}}
            result = self.p.call(tool, **args)["result"]
            text = result["content"][0]["text"]
            self.assertTrue(result["isError"], f"{tool} allowed {tool_id}: {text}")
            self.assertEqual((json.loads(text)["code"], json.loads(text)["decision"]), (code, "deny"), tool)
            self.assertNotIn("inputSchema", text)

    def test_denied_tool_is_refused_by_all_four(self) -> None:
        self.assert_all_four_refuse("beta__secret", "denied")
        _, body = self.p.payload("tool_check", id="beta__secret")
        self.assertEqual(body["rule"], "beta__secret")

    def test_policy_edit_applies_at_next_call(self) -> None:
        self.p.payload("tool_load", id="alpha__echo", reason="r")
        self.p.policy.write_text('[tools]\nallow = ["*"]\ndeny = ["alpha__echo"]\n')
        is_error, body = self.p.payload("tool_call", id="alpha__echo", arguments={})
        self.assertEqual((is_error, body["code"], body["rule"]), (True, "denied", "alpha__echo"))

    def test_unreadable_policy_denies_end_to_end(self) -> None:
        self.p.policy.write_text('[tools]\nallow = ["*"]\n')
        os.chmod(self.p.policy, 0)
        if os.access(self.p.policy, os.R_OK):
            self.skipTest("running as a user who can read a mode-000 file")
        self.assert_all_four_refuse("alpha__echo", "policy_unreadable")


class NoPolicyTests(Base):
    proxy_kwargs = {"policy": None}

    def test_no_policy_flag_denies_every_tool(self) -> None:
        for tool_id in ("alpha__echo", "beta__echo"):
            is_error, body = self.p.payload("tool_check", id=tool_id)
            self.assertEqual((is_error, body["code"]), (True, "policy_unreadable"))


class PolicyTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.path = Path(self._tmp.name) / "policy.toml"

    def tearDown(self) -> None:
        if self.path.exists():
            os.chmod(self.path, 0o600)
        self._tmp.cleanup()

    def check(self, body: bytes | str, tool_id: str = "a__x") -> proxy_policy.Decision:
        self.path.write_bytes(body if isinstance(body, bytes) else body.encode())
        return proxy_policy.check(str(self.path), tool_id)

    def test_deny_wins_and_unmatched_is_denied(self) -> None:
        self.assertEqual(self.check('[tools]\nallow = ["a__*"]\n'), proxy_policy.Decision(True, "a__*", None))
        self.assertEqual(self.check('[tools]\nallow = ["*"]\ndeny = ["a__x"]\n').code, "denied")
        self.assertEqual(self.check('[tools]\nallow = ["b__*"]\n').rule, "no_allow_match")
        self.assertFalse(self.check("[tools]\nallow = []\n").allow)

    def test_unreadable_policy_denies(self) -> None:
        """Each file would allow `a__x` if read; a read failure must deny instead."""
        self.assertEqual(self.check('[tools]\nallow = ["*"]\n').allow, True)  # control: readable, it allows
        os.chmod(self.path, 0)
        cases = [str(self.path), str(Path(self._tmp.name)), str(self.path) + ".missing", None, ""]
        if os.access(self.path, os.R_OK):
            cases = cases[1:]  # root can read a mode-000 file
        for path in cases:
            with self.subTest(path=path):
                d = proxy_policy.check(path, "a__x")
                self.assertEqual((d.allow, d.code, d.rule), (False, "policy_unreadable", "policy_unreadable"))

    def test_malformed_policy_denies(self) -> None:
        """Each body names `*` in allow, so a lenient reader would allow; all must deny."""
        bodies = {
            "bad toml": '[tools\nallow = ["*"]\n',
            "unknown top key": '[tools]\nallow = ["*"]\n[extra]\nx = 1\n',
            "unknown tools key": '[tools]\nallow = ["*"]\nmode = "open"\n',
            "allow not a list": '[tools]\nallow = "*"\n',
            "allow item not a string": '[tools]\nallow = ["*", 1]\n',
            "deny wrong type": '[tools]\nallow = ["*"]\ndeny = "x"\n',
            "tools not a table": 'tools = ["*"]\n',
            "no tools table": 'allow = ["*"]\n',
            "not utf-8": b'[tools]\nallow = ["*\xff"]\n',
        }
        for label, body in bodies.items():
            with self.subTest(label):
                d = self.check(body)
                self.assertEqual((d.allow, d.code), (False, "policy_unreadable"))


class MetricsTests(Base):
    def test_one_record_per_request_with_call_through_apart(self) -> None:
        self.p.rpc("initialize", {"protocolVersion": "2024-11-05", "capabilities": {}})
        _, raw_list = self.p.rpc("tools/list")
        self.p.call("tool_index")
        self.p.call("tool_load", id="alpha__echo", reason="r")
        _, raw_call = self.p.rpc(
            "tools/call", {"name": "tool_call", "arguments": {"id": "alpha__echo", "arguments": {"text": "zq-marker"}}}
        )
        self.p.close()
        rows = self.p.metrics()
        self.assertEqual(
            [(r["method"], r.get("tool"), r["kind"]) for r in rows],
            [
                ("initialize", None, "protocol"),
                ("tools/list", None, "protocol"),
                ("tools/call", "tool_index", "discovery"),
                ("tools/call", "tool_load", "discovery"),
                ("tools/call", "tool_call", "call_through"),
            ],
        )
        self.assertTrue(all(r["round_trips"] == 1 for r in rows))
        self.assertEqual(rows[1]["response_bytes"], len(raw_list))
        self.assertEqual((rows[4]["request_bytes"], rows[4]["response_bytes"]), (len(self.p.sent[5]), len(raw_call)))
        self.assertEqual(
            (rows[4]["upstream_round_trips"], rows[4]["id"], rows[4]["decision"]), (1, "alpha__echo", "allow")
        )
        self.assertNotIn("zq-marker", (self.p.metrics_dir / "tool-proxy-t.jsonl").read_text())

    def test_byte_fields_count_wire_and_model_text(self) -> None:
        """`response_bytes` is the JSON-RPC line on the wire; `content_text_bytes` the text the model gets."""
        self.p.call("tool_load", id="alpha__echo", reason="r")
        index, raw_index = self.p.rpc("tools/call", {"name": "tool_index", "arguments": {}})
        args = {"id": "alpha__echo", "arguments": {"text": 'q"\\é'}}
        call, raw_call = self.p.rpc("tools/call", {"name": "tool_call", "arguments": args})
        self.p.close()
        rows = self.p.metrics()[1:]
        for row, msg, raw in ((rows[0], index, raw_index), (rows[1], call, raw_call)):
            text = msg["result"]["content"][0]["text"]
            self.assertEqual(
                (row["response_bytes"], row["content_text_bytes"]), (len(raw), len(text.encode("utf-8"))), row["tool"]
            )
            self.assertGreater(row["response_bytes"], row["content_text_bytes"])

    def test_unwritable_metrics_is_never_silent(self) -> None:
        """At startup: exit 2. Mid-run: stderr, later requests refused, exit 1. Never a silent exit 0."""
        early = Path(self._tmp.name) / "early"
        (early / "metrics").mkdir(parents=True)
        target = early / "metrics" / "tool-proxy-t.jsonl"
        target.write_text("")
        os.chmod(target, 0o444)
        if os.access(target, os.W_OK):
            self.skipTest("running as a user who can write a read-only file")
        p = Proxy(str(early))
        self.assertEqual(p.close(), 2)
        self.assertIn("metrics target unwritable", (early / "stderr.log").read_text())
        self.p.call("tool_index")
        os.chmod(self.p.metrics_dir / "tool-proxy-t.jsonl", 0o444)
        self.p.call("tool_index")  # answered; its record is lost
        refused = self.p.call("tool_index")
        self.assertEqual(refused["error"]["code"], -32603)
        self.assertEqual(self.p.close(), 1)
        self.assertIn("metrics record lost", (self.p.dir / "stderr.log").read_text())
        self.assertEqual(len(self.p.metrics()), 1)

    def test_metrics_dir_from_environment(self) -> None:
        env_dir = Path(self._tmp.name) / "env-metrics"
        p = self.start(metrics=False, env={"TOOL_PROXY_METRICS_DIR": str(env_dir)})
        p.call("tool_index")
        p.close()
        self.assertEqual(len((env_dir / "tool-proxy-t.jsonl").read_text().splitlines()), 1)


class ConfigTests(unittest.TestCase):
    def test_unusable_servers_config_exits_2(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            bad = {
                "missing": None,
                "no servers": {"mcpServers": {}},
                "http server": {"mcpServers": {"x": {"type": "http", "command": "x"}}},
                "args not strings": {"mcpServers": {"x": {"command": "x", "args": [1]}}},
            }
            for label, body in bad.items():
                with self.subTest(label):
                    cfg = Path(tmp) / "servers.json"
                    cfg.unlink(missing_ok=True)
                    if body is not None:
                        cfg.write_text(json.dumps(body))
                    run = subprocess.run(
                        [sys.executable, str(PROXY), "--servers", str(cfg)],
                        input=b"",
                        capture_output=True,
                        timeout=WAIT,
                    )
                    self.assertEqual(run.returncode, 2, run.stderr)
                    self.assertIn(b"tool-proxy:", run.stderr)

    def test_proxy_imports_only_the_standard_library(self) -> None:
        local = {"proxy_metrics", "proxy_policy", "proxy_upstream"}
        for path in [PROXY, *(PKG / f"{m}.py" for m in local)]:
            tree = ast.parse(path.read_text())
            names = {a.name.split(".")[0] for n in ast.walk(tree) if isinstance(n, ast.Import) for a in n.names}
            names |= {n.module.split(".")[0] for n in ast.walk(tree) if isinstance(n, ast.ImportFrom) and n.module}
            self.assertEqual(names - set(sys.stdlib_module_names) - local - {"__future__"}, set(), path.name)


if __name__ == "__main__":
    unittest.main()
