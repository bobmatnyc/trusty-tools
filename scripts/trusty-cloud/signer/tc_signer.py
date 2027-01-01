# #14140: signer for one live trusty-cloud run.
"""Signing and metering proxy for one live trusty-cloud run, one model: Bedrock us.amazon.ergo-1.0.

Why: the coding container on the node must call Bedrock, and no AWS credential may reach the node: the signer runs on the
Studio. The run has a hard money stop and a hard time stop; Bedrock has no spend limit per credential, so both
are enforced here.
What: one loopback port on the Studio; the node reaches it only through an ssh reverse tunnel (see uds_forward.py).
It signs and forwards only POST converse and converse-stream of us.amazon.ergo-1.0 (every other path: 403,
logged). Before a call is sent its worst case is reserved against the budget; a call that could pass it is
refused and nothing goes upstream. The real cost replaces the reservation afterwards; a call whose usage cannot
be read keeps its worst case. At the deadline every call is refused and the process exits (code 3).
#14692: the run's driver holds one connection (`GET /tc-run/driver`) for its whole life. The kernel closes it when the
driver ends, also by SIGKILL; the signer then admits no call and ends itself. A driver that is slow, stopped or on a
sleeping Mac keeps it open. Without a holder only the deadline and a signal end the signer.
Credentials: one JSON on STDIN at start: `aws configure export-credentials --profile <profile> --format process`
(Expiration optional; the signer's own 30-minute deadline is the limit), or `aws sts` output. Never env, argv or a
file; held in memory only; never logged. The profile may allow more, so this process is the limit: only Bedrock
Converse/ConverseStream of us.amazon.ergo-1.0 in us-east-1 is signed (#14140).
Usage: aws configure export-credentials --profile <profile> --format process | python3 tc_signer.py --port 8711
       [--budget 3.00] [--deadline-min 30] [--log PATH] [--upstream http://127.0.0.1:<port>]
--upstream (rehearsal only) sends to a loopback fake Bedrock (fake_bedrock.py); any other host is refused, and the
start log line says `upstream_fake: true`, which tc-run refuses for a live run.
Log: one JSON line per event on --log (default stdout): no credential, no prompt or reply text.
Wire helpers (SigV4, masking, usage, event stream): tc_wire.py.
Test: tests/test_tc_signer.py
"""
from __future__ import annotations

import argparse
import datetime
import http.client
import http.server
import json
import os
import re
import signal
import socketserver
import sys
import threading
import time
from decimal import Decimal, InvalidOperation
from typing import Any, TextIO

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))  # -I drops the script dir
from tc_wire import (MAX_BODY, PRICE, StreamUsage, Unreadable, cost_of, masked,  # noqa: E402,F401
                     masked_body, read_usage, sign, worst_case)

BIND = "127.0.0.1"               # loopback only; the node reaches it through an ssh reverse tunnel
MODEL = "us.amazon.ergo-1.0"
OPS = {f"/model/{MODEL}/{op}": op for op in ("converse", "converse-stream")}
DEFAULT_REGION = "us-east-1"
DEFAULT_BUDGET = MAX_BUDGET = Decimal("3.00")     # USD; #14140: one run, 3.00 USD hard
DEFAULT_DEADLINE_MIN = MAX_DEADLINE_MIN = 30.0
LOOPBACK = {"127.0.0.1", "::1", "localhost"}
SERVICE = "bedrock"
MAX_STDIN = 64 * 1024
UPSTREAM_TIMEOUT = CLIENT_TIMEOUT = 300
STOP_GRACE = 5.0                 # seconds the deadline stop waits for calls in flight
EXIT_DEADLINE = 3
DRIVER_PATH = "/tc-run/driver"   # #14692
# Only these caller headers go upstream: no caller credential, no x-amz-*, no accept-encoding (a compressed reply
# would hide the usage).
KEEP_HEADERS = {"content-type", "accept", "user-agent"}
HOP_BY_HOP = {"connection", "keep-alive", "proxy-authenticate", "proxy-authorization", "te", "trailer",
              "transfer-encoding", "upgrade", "content-length"}
UNPRICED = {"serviceTier", "performanceConfig", "guardrailConfig"}  # options with no price here


class Credentials:
    """A session credential, in memory only. Its repr shows nothing."""
    __slots__ = ("access_key", "secret_key", "token", "expiration")

    def __init__(self, access_key: str, secret_key: str, token: str, expiration: datetime.datetime | None):
        self.access_key, self.secret_key, self.token, self.expiration = access_key, secret_key, token, expiration

    def __repr__(self) -> str:
        return "Credentials([masked])"

    def secrets(self) -> tuple[str, ...]:
        return tuple(s for s in (self.access_key, self.secret_key, self.token) if s)


def read_credentials(raw: bytes, now: datetime.datetime) -> Credentials:
    """Parse the credential JSON. Every refusal names a field, never a value.

    #14140: SessionToken and Expiration are optional (a profile credential has neither); the signer's own
    deadline replaces the expiry. Precondition: *now* is timezone-aware. Postcondition: expiration is None or
    now < expiration.
    """
    if len(raw) > MAX_STDIN:
        raise SystemExit("signer: stdin is larger than a credential JSON")
    try:
        obj = json.loads(raw)
    except (ValueError, RecursionError):
        raise SystemExit("signer: stdin is not JSON") from None
    if isinstance(obj, dict) and isinstance(obj.get("Credentials"), dict):
        obj = obj["Credentials"]
    names = ("AccessKeyId", "SecretAccessKey")
    if not isinstance(obj, dict) or any(not isinstance(obj.get(n), str) or not obj[n] for n in names):
        raise SystemExit(f"signer: the credential JSON needs {', '.join(names)}")
    for opt in ("SessionToken", "Expiration"):
        if obj.get(opt) is not None and (not isinstance(obj[opt], str) or not obj[opt]):
            raise SystemExit(f"signer: {opt} is not a string")
    token = obj.get("SessionToken") or ""
    if any(not re.fullmatch(r"[!-~]+", v) for v in (obj["AccessKeyId"], obj["SecretAccessKey"], token) if v):
        raise SystemExit("signer: a credential holds a space or a control character")
    exp = None
    if obj.get("Expiration"):
        try:
            exp = datetime.datetime.fromisoformat(obj["Expiration"].replace("Z", "+00:00"))
        except ValueError:
            raise SystemExit("signer: Expiration is not an ISO 8601 time") from None
        if exp.tzinfo is None:
            raise SystemExit("signer: Expiration has no time zone")
        if exp <= now:
            raise SystemExit("signer: the credential has already expired")
    return Credentials(obj["AccessKeyId"], obj["SecretAccessKey"], token, exp)


class Budget:
    """Spent and reserved USD, in memory. Invariant: spent + reserved never passes the limit by a sent call."""

    def __init__(self, limit: Decimal):
        self.limit, self.spent, self.reserved, self.stopped = limit, Decimal(0), Decimal(0), ""
        self.lock = threading.Lock()

    def left(self) -> Decimal:
        return self.limit - self.spent

    def admit(self, worst: Decimal) -> tuple[str, str, int] | None:
        """None when *worst* is reserved, else (code, message, status)."""
        with self.lock:
            if self.stopped:
                return "signer_stopped", f"no more calls are signed ({self.stopped})", 400
            if self.spent + worst > self.limit:
                return "budget_exhausted", (f"this call could pass the {self.limit} USD budget (spent "
                                            f"{self.spent:.4f} USD, worst case of this call {worst:.4f} USD)"), 400
            if self.spent + self.reserved + worst > self.limit:
                return "wait_for_other_calls", "the rest of the budget is reserved by calls in flight", 429
            self.reserved += worst
            return None

    def stop(self, reason: str) -> None:
        """No call is admitted after this, also on a connection that is open already; the first reason stays."""
        with self.lock:
            self.stopped = self.stopped or reason

    def settle(self, worst: Decimal, cost: Decimal | None) -> Decimal:
        """Replace one reservation by the real cost (None: by the worst case). A cost above the reservation voids
        the ceiling, so it stops all further calls."""
        with self.lock:
            self.reserved -= worst
            self.spent += worst if cost is None else cost
            if cost is not None and cost > worst:
                self.stopped = self.stopped or "cost_above_reservation"
            return self.left()


FREE = object()     # a reply that cost nothing (an AWS error reply, or nothing was sent)


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    timeout = CLIENT_TIMEOUT
    server: "SignerServer"

    def log_message(self, format: str, *args: Any) -> None:  # noqa: A002 - the base class name
        return                                               # the base class would log caller-controlled text

    def _refuse(self, op: str, code: str, message: str, status: int) -> None:
        """A local answer, never sent upstream. 400/403 are final (no SDK retry); 429 and 502 may be retried."""
        kind = {429: "ThrottlingException", 502: "ServiceUnavailableException"}.get(status, "TcSignerRefusal")
        mark = "TC-SIGNER-" + code.upper().replace("_", "-")
        text = f"{mark}: trusty-cloud signer refused the call: {message}"
        body = json.dumps({"message": text, "error": {"type": "tc_signer_refusal", "code": mark}}).encode()
        sig = self.server.signer
        sig.log(event="refused", op=op, model=MODEL, status=status, refused=code,
                budget_left_usd=str(sig.budget.left()))
        self.close_connection = True                                   # the request body may be unread
        self._reply(status, [("content-type", "application/json"), ("x-amzn-errortype", kind),
                             ("connection", "close")], body)

    def _reply(self, status: int, headers: list[tuple[str, str]], body: bytes) -> None:
        try:
            self.send_response(status)
            for k, v in headers:
                self.send_header(k, v)
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        except OSError:
            self.close_connection = True

    def _check(self, op: str | None) -> tuple[str, str, int] | None:
        """Why the request must not be signed, or None. Reads no body."""
        sig = self.server.signer
        if sig.past_deadline():
            return "deadline_passed", "the run's time limit has passed", 400
        if op is None:
            return "model_not_allowed", f"only POST converse and converse-stream of {MODEL} are forwarded", 403
        hosts = self.headers.get_all("host") or []
        if len(hosts) != 1 or not sig.host_ok(hosts[0]):
            return "wrong_host", "the host header must name the signer's own address", 400
        scope = re.search(r"Credential=[^/,\s]*/\d{8}/([^/,\s]+)/([^/,\s]+)/", self.headers.get("authorization") or "")
        if scope and scope.group(1) != sig.region:
            return "wrong_region", f"only {sig.region} is allowed", 400
        if scope and scope.group(2) != SERVICE:                       # #14140: only Bedrock is ever signed
            return "wrong_service", f"only the {SERVICE} service is allowed", 400
        lengths = self.headers.get_all("content-length") or []
        if self.headers.get("transfer-encoding") or len(lengths) != 1 or not re.fullmatch(r"[0-9]{1,12}", lengths[0]):
            return "bad_length", "one content-length is needed, and no transfer-encoding", 400
        if int(lengths[0]) > MAX_BODY:
            return "too_large", f"the body is larger than {MAX_BODY} bytes", 400
        return None

    def _driver(self) -> None:
        """#14692: keep the connection until its other side is gone; that ends the signer, whatever happened here."""
        sig = self.server.signer
        if sig.past_deadline() or sig.budget.stopped:
            return self._refuse("driver", "signer_stopped", "the signer is ending", 400)
        if not sig.take_driver():
            return self._refuse("driver", "driver_held", "another connection holds this signer", 409)
        try:
            self._reply(200, [], b"")
            self.connection.settimeout(None)                           # it may be silent for the whole run
            while self.rfile.read(1):
                pass
        except OSError:                                                # a reset: gone too
            pass
        finally:
            self.close_connection = True
            sig.end("driver_gone")

    def _handle(self) -> None:
        sig = self.server.signer
        parts = self.requestline.split(" ")    # raw: the base class folds a doubled leading slash in self.path
        if parts[:2] == ["GET", DRIVER_PATH]:
            return self._driver()
        op = OPS.get(parts[1]) if len(parts) == 3 and parts[0] == "POST" else None
        shown = masked(parts[1][:200], ()) if len(parts) == 3 else "-"
        bad = self._check(op)
        if bad:
            if op is None and bad[0] == "model_not_allowed":
                sig.log(event="path_refused", method=parts[0][:10], path=re.sub(r"[^\w./:%-]", "?", shown))
            return self._refuse(op or "other", *bad)
        size = int(self.headers["content-length"])
        body = self.rfile.read(size)
        if len(body) != size:
            return self._refuse(op, "bad_length", "the body is shorter than its content-length", 400)
        try:
            request = json.loads(body)
        except (ValueError, RecursionError):
            request = None
        if not isinstance(request, dict):
            return self._refuse(op, "bad_body", "the body is not a JSON object", 400)
        if UNPRICED & set(request):
            return self._refuse(op, "unpriced_option", "a service tier, latency or guardrail option has no price "
                                "here", 400)
        worst = worst_case(body, request)
        refusal = sig.budget.admit(worst)
        if refusal:
            return self._refuse(op, *refusal)
        with sig.lock:
            sig.active += 1
        self.settled, self.call, self.started = False, (op, worst), time.monotonic()
        try:
            self._forward(op, body)
        finally:
            if not self.settled:                                       # an error this code did not foresee
                self._settle(0, "-", None, "internal_error")
            with sig.lock:
                sig.active -= 1

    def _settle(self, status: int, request_id: str, usage: Any, failure: str = "") -> None:
        """Book and log the call in flight."""
        op, worst = self.call
        tokens: dict[str, int] = {}
        cost = None if failure else Decimal(0)
        if not failure and usage is not FREE:
            try:
                tokens = read_usage(usage)
                cost = cost_of(tokens)
            except Unreadable as exc:
                failure, cost = str(exc), None
        left = self.server.signer.budget.settle(worst, cost)
        self.settled = True
        self.server.signer.log(
            event="call", op=op, model=MODEL, status=status, input_tokens=tokens.get("input", 0),
            output_tokens=tokens.get("output", 0), cache_read_tokens=tokens.get("cache_read", 0),
            cache_write_tokens=tokens.get("cache_write", 0),
            latency_ms=round((time.monotonic() - self.started) * 1000), cost_usd=str(worst if cost is None else cost),
            cost_is_worst_case=cost is None, budget_left_usd=str(left), refused=failure, request_id=request_id)

    def _forward(self, op: str, body: bytes) -> None:
        sig = self.server.signer
        scheme, host, port = sig.upstream
        cls = http.client.HTTPSConnection if scheme == "https" else http.client.HTTPConnection
        conn = cls(host, port, timeout=UPSTREAM_TIMEOUT)
        name = f"[{host}]" if ":" in host else host
        netloc = name if port is None else f"{name}:{port}"
        path = f"/model/{MODEL}/{op}"
        stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
        c = sig.credentials
        headers = [(k, v) for k, v in self.headers.items() if k.lower() in KEEP_HEADERS]
        headers += sign("POST", netloc, path, "", body, c.access_key, c.secret_key, c.token, sig.region, "bedrock",
                        stamp).items()
        try:
            try:
                conn.connect()
            except OSError:                                            # nothing was sent, so nothing was spent
                self._settle(502, "local", FREE)
                return self._refuse(op, "upstream_unreachable", "no connection to Bedrock; nothing was sent", 502)
            try:
                conn.putrequest("POST", path, skip_host=True, skip_accept_encoding=True)
                for k, v in [*headers, ("content-length", str(len(body)))]:
                    conn.putheader(k, v)
                conn.endheaders(body)
                resp = conn.getresponse()
                rid = resp.getheader("x-amzn-requestid") or "-"
                rid = rid if re.fullmatch(r"[A-Za-z0-9-]{1,64}", rid) else "-"
                out = [(k, v) for k, v in resp.getheaders() if k.lower() not in HOP_BY_HOP]
                stream = op == "converse-stream" and resp.status == 200
                data = b"" if stream else resp.read()
            except (OSError, http.client.HTTPException):
                self._settle(502, "-", None, "reply_missing")
                return self._refuse(op, "reply_missing", "the Bedrock reply was lost; its worst case is charged", 502)
            if stream:
                return self._stream(resp, rid, out)
            usage: Any = FREE if resp.status >= 400 else None
            if resp.status == 200:
                try:
                    usage = json.loads(data).get("usage")
                except (ValueError, AttributeError, RecursionError):
                    usage = None
            self._settle(resp.status, rid, usage)
            if resp.status >= 400:
                data = masked_body(data, c.secrets())
                out = [(k, masked(v, c.secrets())) for k, v in out]
            self._reply(resp.status, out, data)
        finally:
            conn.close()

    def _stream(self, resp: http.client.HTTPResponse, rid: str, headers: list[tuple[str, str]]) -> None:
        """Pass each event on as it arrives. When the client leaves, the rest is still read, so its cost is charged."""
        reader, gone = StreamUsage(), False
        self.send_response(resp.status)
        for k, v in headers:
            self.send_header(k, v)
        self.send_header("transfer-encoding", "chunked")
        try:
            self.end_headers()
        except OSError:
            gone = self.close_connection = True
        try:
            while True:
                chunk = resp.read1(65536)
                frames = reader.feed(chunk)
                if (reader.done or not chunk) and not self.settled:
                    self._settle(resp.status, rid, reader.result())
                try:
                    if not gone and (frames or not chunk):             # an empty chunk ends the reply
                        self.wfile.write(b"%x\r\n%s\r\n" % (len(frames), frames))
                        self.wfile.flush()
                except OSError:
                    gone = self.close_connection = True
                if not chunk:
                    return
        except (Unreadable, OSError, http.client.HTTPException) as exc:
            self.close_connection = True                               # no terminator: the client sees a broken reply
            if not self.settled:
                self._settle(resp.status, rid, None, str(exc) if isinstance(exc, Unreadable) else "stream_cut_off")

    def __getattr__(self, name: str) -> Any:
        if name.startswith("do_"):                                     # every method reaches _handle and its check
            return self._handle
        raise AttributeError(name)


class SignerServer(socketserver.ThreadingMixIn, socketserver.TCPServer):
    daemon_threads = allow_reuse_address = True
    request_queue_size = 64
    signer: "Signer"

    def handle_error(self, request: Any, client_address: Any) -> None:
        exc = sys.exc_info()[0]                                        # the traceback could hold a header value
        self.signer.log(event="internal_error", kind=exc.__name__ if exc else "-")


class Signer:
    def __init__(self, credentials: Credentials, *, port: int,
                 budget: Decimal = DEFAULT_BUDGET, deadline_s: float = DEFAULT_DEADLINE_MIN * 60,
                 region: str = DEFAULT_REGION, upstream: tuple | None = None, out: TextIO | None = None):
        if not 0 < budget <= MAX_BUDGET:
            raise SystemExit(f"signer: the budget must be above 0 and at most {MAX_BUDGET} USD")
        if not 0 < deadline_s <= MAX_DEADLINE_MIN * 60:
            raise SystemExit(f"signer: the deadline must be above 0 and at most {MAX_DEADLINE_MIN:g} minutes")
        if region != DEFAULT_REGION:                                   # #14140: one region, us-east-1
            raise SystemExit(f"signer: only {DEFAULT_REGION} is allowed")
        if upstream is not None:
            check_upstream(upstream[0], upstream[1])
        self.credentials, self.region, self.budget = credentials, region, Budget(budget)
        self.upstream = upstream or ("https", f"bedrock-runtime.{region}.amazonaws.com", None)
        self.upstream_fake = upstream is not None
        self.out, self.log_lock, self.lock, self.active = out or sys.stdout, threading.Lock(), threading.Lock(), 0
        # The credential expires first if it is closer: no call is signed with an expired session.
        # #14140: a profile credential has no expiry; the deadline alone is the limit.
        life = deadline_s if credentials.expiration is None else \
            (credentials.expiration - datetime.datetime.now(datetime.timezone.utc)).total_seconds()
        self.deadline = time.monotonic() + min(deadline_s, life)
        self.stop, self.reason, self.driver = threading.Event(), "", False
        self.server = SignerServer((BIND, port), Handler)
        self.server.signer = self
        self.port = self.server.server_address[1]

    def host_ok(self, host: str) -> bool:
        name, _, port = host.rpartition(":") if ":" in host else (host, "", "")
        return name in ("127.0.0.1", "localhost") and (not port or port.isdigit())

    def past_deadline(self) -> bool:
        return time.monotonic() >= self.deadline

    def log(self, **fields: Any) -> None:
        stamp = datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="milliseconds")
        with self.log_lock:
            try:
                print(json.dumps({"time": stamp, **fields}), file=self.out, flush=True)
            except (OSError, ValueError):
                pass

    def start(self) -> None:
        # #14140: pid lets tc-run on the Studio watch this process and stop the run when it is gone.
        scheme, host, port = self.upstream
        name = f"[{host}]" if ":" in host else host
        exp = self.credentials.expiration
        self.log(event="start", pid=os.getpid(), model=MODEL, port=self.port, region=self.region,
                 budget_usd=str(self.budget.limit),
                 deadline_s=round(self.deadline - time.monotonic()),
                 credential_expires=exp.isoformat() if exp else "none",
                 upstream=f"{scheme}://{name}" + (f":{port}" if port else ""), upstream_fake=self.upstream_fake)
        threading.Thread(target=self.server.serve_forever, args=(0.05,), daemon=True).start()

    def take_driver(self) -> bool:
        """#14692: whether the caller is the run's driver: the first who asks, and nobody after it."""
        with self.lock:
            free, self.driver = not self.driver, True
            return free

    def end(self, reason: str) -> None:
        """End the wait. The first reason stays. A signal handler calls this too, so it takes no lock."""
        self.reason = self.reason or reason
        self.stop.set()

    def wait(self) -> str:
        """Block until the deadline or `end`; returns "deadline", "signal" or "driver_gone"."""
        while not self.stop.wait(min(1.0, max(0.0, self.deadline - time.monotonic()))):
            if self.past_deadline():
                return "deadline"
        return self.reason or "signal"

    def close(self, reason: str) -> None:
        """Admit no call, close the port, wait up to STOP_GRACE for calls in flight, log the final state."""
        self.budget.stop(reason)
        if reason == "driver_gone":
            self.log(event="ending", reason=reason)                    # a verb of tc-run then waits, and sends no signal
        self.server.shutdown()
        self.server.server_close()
        end = time.monotonic() + STOP_GRACE
        while self.active and time.monotonic() < end:
            time.sleep(0.02)
        self.log(event="stop", reason=reason, spent_usd=str(self.budget.spent),
                 reserved_usd=str(self.budget.reserved), budget_left_usd=str(self.budget.left()),
                 calls_in_flight=self.active)


def check_upstream(scheme: str, host: str) -> None:
    """#14140: a non-default upstream is a loopback fake only; Bedrock itself is never named here."""
    if scheme not in ("http", "https") or host not in LOOPBACK:
        raise SystemExit("signer: --upstream must be http(s)://127.0.0.1|[::1]|localhost:<port> (loopback only)")


def parse_upstream(url: str) -> tuple[str, str, int | None]:
    """`http://127.0.0.1:8790` -> ("http", "127.0.0.1", 8790); anything but a bare loopback origin is refused."""
    from urllib.parse import urlsplit

    try:
        parts = urlsplit(url)
        port = parts.port
    except ValueError:
        raise SystemExit("signer: --upstream is not a URL") from None
    if parts.username or parts.password or parts.path not in ("", "/") or parts.query or parts.fragment:
        raise SystemExit("signer: --upstream must be a bare origin, loopback only")
    check_upstream(parts.scheme, parts.hostname or "")
    return parts.scheme, parts.hostname or "", port


def main(argv: list[str], stdin: Any = None) -> int:
    p = argparse.ArgumentParser(prog="tc_signer.py", description="trusty-cloud Ergo signer; credentials on stdin")
    p.add_argument("--port", type=int, required=True)
    p.add_argument("--budget", default=str(DEFAULT_BUDGET))
    p.add_argument("--deadline-min", type=float, default=DEFAULT_DEADLINE_MIN)
    p.add_argument("--region", default=DEFAULT_REGION)
    p.add_argument("--log")
    p.add_argument("--upstream", help="rehearsal only: a loopback fake Bedrock, e.g. http://127.0.0.1:8790")
    a = p.parse_args(argv)
    upstream = parse_upstream(a.upstream) if a.upstream else None
    try:
        budget = Decimal(a.budget)
    except InvalidOperation:
        raise SystemExit("signer: --budget is not a number") from None
    stdin = stdin or sys.stdin.buffer
    if hasattr(stdin, "isatty") and stdin.isatty():
        raise SystemExit("signer: pipe the assume-role JSON into stdin")
    creds = read_credentials(stdin.read(MAX_STDIN + 1), datetime.datetime.now(datetime.timezone.utc))
    out = open(a.log, "a", encoding="utf-8") if a.log else None
    signer = Signer(creds, port=a.port, budget=budget, deadline_s=a.deadline_min * 60,
                    region=a.region, upstream=upstream, out=out)
    for s in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):          # SIGHUP: the ssh session ended
        signal.signal(s, lambda *_: signer.end("signal"))
    signer.start()
    reason = signer.wait()
    signer.close(reason)
    return EXIT_DEADLINE if reason == "deadline" else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
