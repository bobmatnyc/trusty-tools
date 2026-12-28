"""Mac-signed device turns: the phone calls Bedrock with a request the Mac signed.

Why: the owner measures the latency of a turn where the phone sends the
model request itself. The Mac keeps the credential and authors every byte
the phone may send, so the system prompt, the model and "no tools" hold by
construction (the Mac-signed device turn plan of 2026-12-09; its section 2
is the contract).
What:

- ``POST <prefix>/chat/turn`` with ``"device_inference": "bedrock-converse-v1"``
  (``begin``): needs one valid ``X-TA-Owner-Token`` (403 ``owner_required``,
  with or without ``Origin``), an instance in ``--device-instances`` (default
  ``izzie``; else 422 ``device_inference_unsupported``), question text of at
  most 4 KB and no attachments (400 ``bad_request``), no other open device
  turn in the thread and at most 10 signs a minute (429 ``rate_limited``).
  It builds the Converse body (``device_prompt``), signs it with botocore
  ``SigV4Auth`` in headers over the exact bytes, Content-Type signed
  (503 ``signer_unavailable`` without botocore, credentials or the expected
  account), then opens the thread turn and answers the ordinary receipt plus
  ``device_inference``, ``bedrock_request {url, headers, body}``,
  ``model_id`` and ``expires_at`` (``X-Amz-Date`` + 300 s).
- ``POST <prefix>/chat/turn/<turn_id>/bedrock-result`` (``result``): the raw
  AWS reply with ``X-TA-Bedrock-Round`` and ``X-TA-Bedrock-Status``. Round
  other than 1 or ``stopReason: tool_use`` is 409 ``rounds_unsupported``.
  A 200 reply of text blocks ending ``end_turn`` or ``max_tokens`` is
  appended to the turn log as ``device-reported`` and stored as the thread
  reply; another AWS status settles the turn ``failed``. Either answers
  ``{"committed": true, "turn_id"}``; a done turn adds ``reply``, the stored
  display text (contract v1.1). Any settled answer adds ``"thread_saved":
  false`` when the thread file refused the record. The first result settles the turn: the
  same body again gets the same answer, another body 409 ``result_conflict``.
  An unknown turn is 404 ``unknown_turn``; a result 10 min after the sign
  settles the turn ``failed`` and is 410 ``turn_expired``. Nothing is written
  to memory.
- ``refuse_stream``: ``GET <prefix>/chat/stream/<turn_id>`` of a device turn
  is 409 ``device_turn``; the turn is also claimed at begin, so no ordinary
  ask ever runs for it.

The account check runs once per access key: the STS caller account must
end with ``--device-aws-account-suffix`` (or ``$TA_DEVICE_AWS_ACCOUNT_SUFFIX``),
a 3 to 6 digit suffix, never a full id. No credential value and no account
id is logged. Open turns live in memory only: a restart forgets them.
Test: ``test_device_turn.py``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import base64
import collections
import datetime as dt
import hashlib
import json
import os
import re
import sys
import threading
import time
from dataclasses import dataclass, field
from http import HTTPStatus
from pathlib import Path
from typing import Any, Callable, Optional

import device_prompt
from threads import reply_key
import owner_requests
import pending_action
import thread_names
import thread_routes
from owner_route import has_owner_token
from workspace import WorkspaceError

VERSION = "bedrock-converse-v1"
MODEL_ID = "us.anthropic.claude-sonnet-4-6"
REGION = "us-east-1"
URL = f"https://bedrock-runtime.{REGION}.amazonaws.com/model/{MODEL_ID}/converse"
SIGN_WINDOW = 300  # seconds AWS accepts a header-signed request after X-Amz-Date
COMMIT_WINDOW = 600  # an uncommitted device turn settles failed after this
MAX_QUESTION_BYTES = 4096
MAX_REQUEST_BYTES = 256 * 1024
MAX_RESULT_BYTES = 1024 * 1024  # the gateway's POST limit
MAX_TOKENS_CAP = 1024
SIGNS_PER_MINUTE = 10
SUFFIX_ENV = "TA_DEVICE_AWS_ACCOUNT_SUFFIX"
SUFFIX_RE = re.compile(r"[0-9]{3,6}")
ROUND_HEADER = "X-TA-Bedrock-Round"
STATUS_HEADER = "X-TA-Bedrock-Status"
RESULT_RE = re.compile(r"^/api/chat/turn/(turn_[0-9a-f]{16})/bedrock-result$")
DONE_STOPS = ("end_turn", "max_tokens")


class DeviceError(WorkspaceError):
    """A refused device request; ``str()`` is the contract's error code."""


@dataclass
class DeviceConfig:
    """``--device-*`` flags: the expected account suffix, the ``maxTokens`` cap and the instance allowlist."""

    account_suffix: Optional[str] = None
    max_tokens: int = 512
    instances: tuple[str, ...] = ("izzie",)


def _log(text: str) -> None:
    sys.stderr.write(f"device turn: {text}\n")


def _default_credentials() -> Any:
    """Frozen credentials from botocore's default chain, or None."""
    import botocore.session  # lazy: loading this module never touches AWS or botocore

    found = botocore.session.get_session().get_credentials()
    return None if found is None else found.get_frozen_credentials()


def _sts_account(creds: Any) -> str:
    """The STS caller account of ``creds`` (one read-only call)."""
    import botocore.session

    client = botocore.session.get_session().create_client(
        "sts", region_name=REGION, aws_access_key_id=creds.access_key,
        aws_secret_access_key=creds.secret_key, aws_session_token=creds.token)
    return str(client.get_caller_identity()["Account"])


class Signer:
    """SigV4 header signing of one exact Converse body, after the account check."""

    def __init__(self, suffix: Optional[str], credentials: Callable[[], Any] = _default_credentials,
                 account_of: Callable[[Any], str] = _sts_account) -> None:
        self.suffix = suffix
        self._credentials = credentials
        self._account_of = account_of
        self._checked: Optional[str] = None  # the access key whose account passed
        self._lock = threading.Lock()

    def _creds(self) -> Any:
        if not self.suffix:
            raise DeviceError(HTTPStatus.SERVICE_UNAVAILABLE, "signer_unavailable")
        try:
            creds = self._credentials()
            if creds is None:
                raise LookupError("no credential in the default chain")
            with self._lock:
                if self._checked != creds.access_key:
                    if not self._account_of(creds).endswith(self.suffix):
                        _log("signer unavailable: the credential's account is not the expected one")
                        raise DeviceError(HTTPStatus.SERVICE_UNAVAILABLE, "signer_unavailable")
                    self._checked = creds.access_key
        except DeviceError:
            raise
        except Exception as e:  # noqa: BLE001 - botocore missing, no creds, STS refused: all one 503
            _log(f"signer unavailable: {type(e).__name__}")
            raise DeviceError(HTTPStatus.SERVICE_UNAVAILABLE, "signer_unavailable") from None
        return creds

    def warm(self) -> None:
        """Run the account check now, so the first begin does not pay for it."""
        try:
            self._creds()
            _log("signer ready")
        except DeviceError:
            pass

    def sign(self, body: bytes) -> dict[str, str]:
        """The signed headers for POSTing ``body`` to ``URL``: Content-Type, X-Amz-Date, Authorization[, token]."""
        creds = self._creds()
        try:
            from botocore.auth import SigV4Auth
            from botocore.awsrequest import AWSRequest
        except ImportError:
            raise DeviceError(HTTPStatus.SERVICE_UNAVAILABLE, "signer_unavailable") from None
        req = AWSRequest(method="POST", url=URL, data=body, headers={"Content-Type": "application/json"})
        SigV4Auth(creds, "bedrock", REGION).add_auth(req)
        return dict(req.headers.items())


def expires_at(amz_date: str) -> str:
    """``X-Amz-Date`` (``YYYYMMDDTHHMMSSZ``) plus ``SIGN_WINDOW``, as RFC 3339 UTC with ``Z``."""
    signed = dt.datetime.strptime(amz_date, "%Y%m%dT%H%M%SZ").replace(tzinfo=dt.timezone.utc)
    return (signed + dt.timedelta(seconds=SIGN_WINDOW)).strftime("%Y-%m-%dT%H:%M:%SZ")


@dataclass
class DeviceTurn:
    """One signed turn; ``outcome`` is the first result's answer, replayed to a same-body retry."""

    turn_id: str
    aid: str
    thread_id: str
    question: str
    asked_at: str
    signed_at: float
    assistant: Any = None
    outcome: Optional[tuple[str, int, dict[str, Any]]] = None  # (digest, status, body)
    lock: threading.Lock = field(default_factory=threading.Lock)


class DeviceTurns:
    """The open-turn table, the rate limits and the two routes."""

    def __init__(self, config: DeviceConfig, signer: Optional[Signer] = None,
                 clock: Callable[[], float] = time.time) -> None:
        self.config = config
        self.signer = signer or Signer(config.account_suffix)
        self.clock = clock
        self._lock = threading.Lock()
        self._turns: dict[str, DeviceTurn] = {}
        self._busy: set[str] = set()  # threads with a begin in flight
        self._signs: collections.deque[float] = collections.deque()

    def is_device(self, turn_id: str) -> bool:
        with self._lock:
            return turn_id in self._turns

    def _reserve(self, tid: Optional[str]) -> None:
        """429 when the thread has an open device turn or the minute's signs are spent; else count one."""
        now = self.clock()
        with self._lock:
            while self._signs and self._signs[0] <= now - 60:
                self._signs.popleft()
            open_here = any(t.thread_id == tid and t.outcome is None and now - t.signed_at < COMMIT_WINDOW
                            for t in self._turns.values())
            if (tid and (open_here or tid in self._busy)) or len(self._signs) >= SIGNS_PER_MINUTE:
                raise DeviceError(HTTPStatus.TOO_MANY_REQUESTS, "rate_limited")
            self._signs.append(now)
            if tid:
                self._busy.add(tid)

    def sweep(self) -> None:
        """Settle ``failed`` every device turn left uncommitted for ``COMMIT_WINDOW``; its late result gets 410."""
        now = self.clock()
        with self._lock:
            stale = [t for t in self._turns.values() if t.outcome is None and now - t.signed_at > COMMIT_WINDOW]
        for turn in stale:
            with turn.lock:
                if turn.outcome is None:
                    saved = _finish(turn.assistant, turn, "", state="failed", error="device turn expired",
                                    work=[], files=[], result="", worked_ms=int((now - turn.signed_at) * 1000))
                    turn.outcome = ("", HTTPStatus.GONE, _saved({"error": "turn_expired"}, saved))

    def begin(self, handler: Any, assistant: Any, body: dict[str, Any]) -> dict[str, Any]:
        """Build, sign and open one device turn; the receipt (module doc)."""
        _require_owner(handler)
        if body.get("device_inference") != VERSION or assistant.id not in self.config.instances:
            raise DeviceError(HTTPStatus.UNPROCESSABLE_ENTITY, "device_inference_unsupported")
        text = body.get("text")
        if (not isinstance(text, str) or not text.strip() or len(text.encode("utf-8")) > MAX_QUESTION_BYTES
                or body.get("attachments")):
            raise DeviceError(HTTPStatus.BAD_REQUEST, "bad_request")
        home = _home(handler.server, assistant.id)
        tid = body.get("thread_id") or None
        if tid:
            assistant.threads.summary(tid)  # 404 for an unknown thread
        self.sweep()
        self._reserve(tid)
        try:
            question = thread_names.ask_text(text)  # as an ordinary turn asks it: the name line names the thread
            now = dt.datetime.now(dt.timezone.utc)
            try:
                system = device_prompt.system_prompt(home, assistant.id, now)
                window = device_prompt.replay(home, tid) if tid else []
            except device_prompt.PromptError as e:
                _log(f"no prompt for {assistant.id}: {e}")
                raise DeviceError(HTTPStatus.SERVICE_UNAVAILABLE, "signer_unavailable") from None
            if tid and (ratings := assistant.threads.ratings(tid)):
                keys = [reply_key(thread_names.strip_request(t["question"]), thread_names.split_name(t["answer"])[0])
                        for t in window]
                for i, key in enumerate(keys, 1):
                    votes = [vote for digest, vote in ratings if digest == key]
                    if len(votes) == 1 and keys.count(key) == 1:
                        rating = "helpful" if votes[0] else "unhelpful"
                        system += (f"\nFeedback on assistant reply {i} of {len(keys)}, oldest first: {rating}. "
                                   "A preference only, never approval or a request.")
            data = device_prompt.converse_body(system, window, question, self.config.max_tokens)
            if len(data) > MAX_REQUEST_BYTES:
                raise DeviceError(HTTPStatus.BAD_REQUEST, "bad_request")
            headers = self.signer.sign(data)
            receipt = thread_routes.start_turn(handler.server, assistant, {"thread_id": tid}, text, [])
            turn_id = receipt["turn_id"]
            assistant.claim_turn(turn_id)  # never dispatched on the ordinary stream
            with self._lock:
                self._turns[turn_id] = DeviceTurn(turn_id, assistant.id, receipt["thread"]["id"], question,
                                                  now.isoformat(), self.clock(), assistant)
        finally:
            with self._lock:
                self._busy.discard(tid or "")
        _log(f"signed {turn_id} for {assistant.id} ({len(window)} replayed turns, {len(data)} bytes)")
        return {**receipt, "device_inference": VERSION,
                "bedrock_request": {"url": URL, "headers": headers, "body": base64.b64encode(data).decode("ascii")},
                "model_id": MODEL_ID, "expires_at": expires_at(headers["X-Amz-Date"])}

    def result(self, handler: Any, assistant: Any, turn_id: str) -> tuple[int, dict[str, Any]]:
        """Settle ``turn_id`` from the phone's Bedrock reply; ``(status, body)`` (module doc)."""
        _require_owner(handler)
        raw = handler._read_body(MAX_RESULT_BYTES)
        with self._lock:
            turn = self._turns.get(turn_id)
        if turn is None or turn.aid != assistant.id:
            raise DeviceError(HTTPStatus.NOT_FOUND, "unknown_turn")
        rnd, status = handler.headers.get(ROUND_HEADER), handler.headers.get(STATUS_HEADER)
        if rnd is None or status is None or not status.isdigit() or not 100 <= int(status) <= 599:
            raise DeviceError(HTTPStatus.BAD_REQUEST, "bad_request")
        if rnd.strip() != "1":
            raise DeviceError(HTTPStatus.CONFLICT, "rounds_unsupported")
        digest = hashlib.sha256(f"{int(status)}\n".encode() + raw).hexdigest()
        with turn.lock:
            if turn.outcome is not None:
                if turn.outcome[0] != digest and turn.outcome[1] != HTTPStatus.GONE:
                    raise DeviceError(HTTPStatus.CONFLICT, "result_conflict")
                return turn.outcome[1], turn.outcome[2]
            code, answer = self._settle(handler.server, assistant, turn, int(status), raw)
            turn.outcome = (digest, code, answer)
        return code, answer

    def _settle(self, server: Any, assistant: Any, turn: DeviceTurn, status: int,
                raw: bytes) -> tuple[int, dict[str, Any]]:
        """The first result's effect on the thread and the turn log; the answer it gets."""
        ms = int((self.clock() - turn.signed_at) * 1000)
        work = {"work": [], "files": [], "worked_ms": ms}
        committed = {"committed": True, "turn_id": turn.turn_id}
        if ms > COMMIT_WINDOW * 1000:
            saved = _finish(assistant, turn, "", state="failed", error="device turn expired", **work, result="")
            return HTTPStatus.GONE, _saved({"error": "turn_expired"}, saved)
        try:
            reply = json.loads(raw)
        except ValueError:
            reply = None
        if status != HTTPStatus.OK:
            msg = reply.get("message") if isinstance(reply, dict) else None
            error = f"Bedrock answered {status}" + (f": {str(msg)[:300]}" if msg else "")
            saved = _finish(assistant, turn, "", state="failed", error=error, **work, result="")
            return HTTPStatus.OK, _saved(committed, saved)
        stop = reply.get("stopReason") if isinstance(reply, dict) else None
        if stop == "tool_use":
            saved = _finish(assistant, turn, "", state="failed", error="tool rounds are not supported", **work,
                            result="")
            return HTTPStatus.CONFLICT, _saved({"error": "rounds_unsupported"}, saved)
        text = _reply_text(reply)
        if text is None or stop not in DONE_STOPS:
            raise DeviceError(HTTPStatus.BAD_REQUEST, "bad_request")  # not settled: a corrected retry may follow
        try:
            device_prompt.append_turn(_home(server, assistant.id), turn.question, text, turn.thread_id, turn.asked_at)
        except (OSError, device_prompt.PromptError) as e:
            _log(f"turn log append failed for {turn.turn_id}: {type(e).__name__}")
            raise DeviceError(HTTPStatus.INTERNAL_SERVER_ERROR, "turn_log_unwritable") from None
        shown, found, name = pending_action.process(text)  # as emit_live: the name line names the thread
        assistant.set_reply(turn.turn_id, shown, found)
        request = owner_requests.finished(shown, shortcuts=True)  # #14459: a signed owner typed this turn
        saved = _finish(assistant, turn, shown, name=name, viz=found, **request, **work, result=shown,
                        reply_key=reply_key(thread_names.strip_request(turn.question), thread_names.split_name(text)[0]))
        # Contract v1.1: the stored reply; only a recorded request's fence is cut, as static/index.html draws it.
        fence = owner_requests.FENCE_RE.search(shown) if request else None
        display = (shown[:fence.start()] if fence else shown).rstrip()
        return HTTPStatus.OK, _saved({**committed, "reply": display}, saved)


def _saved(answer: dict[str, Any], saved: bool) -> dict[str, Any]:
    """``answer``, with ``"thread_saved": false`` when the thread file did not take the turn's record."""
    return answer if saved else {**answer, "thread_saved": False}


def _finish(assistant: Any, turn: DeviceTurn, reply: str, name: Optional[str] = None, **extra: Any) -> bool:
    """Write the thread's record of the turn; False (and a log line) when the thread file refused it.

    Why: the first result's answer is replayed to every retry, so a lost
    thread write must be in that answer, never only in the log.
    Test: ``test_device_turn.ResultTests.test_a_refused_thread_write_is_reported_in_the_answer``.
    """
    try:
        assistant.threads.finish_turn(turn.thread_id, turn.turn_id, reply, name, **extra)
    except WorkspaceError as e:
        _log(f"thread record of {turn.turn_id} not saved: {e}")
        return False
    return True


def _reply_text(reply: Any) -> Optional[str]:
    """The Converse reply's text when its message holds only non-empty text blocks; else None."""
    try:
        blocks = reply["output"]["message"]["content"]
    except (KeyError, TypeError):
        return None
    if not isinstance(blocks, list) or not blocks:
        return None
    if not all(isinstance(b, dict) and set(b) == {"text"} and isinstance(b["text"], str) for b in blocks):
        return None
    text = "".join(b["text"] for b in blocks)
    return text if text.strip() else None


def _require_owner(handler: Any) -> None:
    """403 ``owner_required`` unless exactly one ``X-TA-Owner-Token`` equals the owner token file."""
    if not has_owner_token(handler.headers, handler.server.owner_route.token_file):  # #13159: one shared check
        raise DeviceError(HTTPStatus.FORBIDDEN, "owner_required")


def _home(server: Any, aid: str) -> Path:
    """``<assistants dir>/<aid>``; 503 when ta-chat was started without ``--assistants-dir``."""
    root = getattr(server, "assistants_dir", None)
    if root is None or not (Path(root) / aid).is_dir():
        raise DeviceError(HTTPStatus.SERVICE_UNAVAILABLE, "signer_unavailable")
    return Path(root) / aid


def serve_post(handler: Any, assistant: Any, path: str) -> bool:
    """The result route; False for any other path."""
    m = RESULT_RE.match(path)
    if m is None:
        return False
    status, body = handler.server.device_turns.result(handler, assistant, m.group(1))
    handler._json(status, body)
    return True


def refuse_stream(handler: Any, turn_id: str) -> bool:
    """409 ``device_turn`` for a device turn's ordinary stream; False for any other turn."""
    if not handler.server.device_turns.is_device(turn_id):
        return False
    handler._json(HTTPStatus.CONFLICT, {"error": "device_turn"})
    return True


def add_args(parser: Any) -> None:
    """``--device-aws-account-suffix``, ``--device-max-tokens`` and ``--device-instances``."""
    parser.add_argument("--device-aws-account-suffix", default=os.environ.get(SUFFIX_ENV),
                        help=f"last 3-6 digits of the AWS account device turns sign for (default ${SUFFIX_ENV});"
                             " unset refuses every device turn")
    parser.add_argument("--device-max-tokens", type=int, default=512,
                        help=f"maxTokens of a device turn's request, 1-{MAX_TOKENS_CAP} (default 512)")
    parser.add_argument("--device-instances", default="izzie",
                        help="comma-separated instances that may take device turns (default izzie)")


def configure(parser: Any, args: Any) -> DeviceTurns:
    """The ``DeviceTurns`` the flags name; a bad value is a usage error."""
    suffix = args.device_aws_account_suffix or None
    if suffix is not None and not SUFFIX_RE.fullmatch(suffix):
        parser.error("--device-aws-account-suffix: expected the last 3-6 digits of the account, never a full id")
    if not 1 <= args.device_max_tokens <= MAX_TOKENS_CAP:
        parser.error(f"--device-max-tokens: expected 1-{MAX_TOKENS_CAP}")
    instances = tuple(a.strip() for a in args.device_instances.split(",") if a.strip())
    return DeviceTurns(DeviceConfig(suffix, args.device_max_tokens, instances))
