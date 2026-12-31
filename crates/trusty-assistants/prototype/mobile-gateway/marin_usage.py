"""Marin speech use per day and month, kept beside the gateway's state (#14837).

Why: every client speaks through a gateway, so one count there covers them all.
What: the speech worker sends the provider's `usage` numbers of each response to the relay as a
{"usage": ...} frame (`UsageTally`), which the relay never forwards. `count_use` adds each session (seconds spoken, those
numbers) to a per-day total in `marin-usage.json` through `Ledger`. Neither holds audio or text. Both gateway
processes write the same file under an flock; each write replaces the file whole. `serve` answers the signed
GET /api/speech/usage. marin_speech imports this module, so it imports nothing from there.
The daily limit (#14837, contract agreed with the Voice team): a signed POST /api/speech/conversation starts a
conversation with a random id bound to the device; `admit` lets a speech request with a live id go on, and checks any
other one as a new start against today's spend. The live ids are kept in the same file as the totals.
Test: `test_marin_usage.py`.
"""
from contextlib import contextmanager
import datetime
import fcntl
import json
import math
import os
from pathlib import Path
import re
import secrets
import sys
import tempfile
import threading
import time

LEDGER = "marin-usage.json"
SETTINGS = "marin-usage-settings.json"
ROUTE = "/api/speech/usage"
MAX_DAYS = 400  # bounds the file; a month total needs at most 31 of them
MAX_FIELDS = 32
# USD per spoken minute. #14837: no source for it is cited in this repository; it is the setting
# `price_per_minute_usd` in SETTINGS.
PRICE_PER_MINUTE = 0.024
OWNER_LIMIT_USD = 20  # #14837: owner limit 20 USD/day when no setting exists
# An explicit `"spend_limit_usd": null` in SETTINGS means no limit; a missing file or key never does.
DEFAULTS = {"price_per_minute_usd": PRICE_PER_MINUTE, "spend_limit_usd": OWNER_LIMIT_USD}
# A usage field name, flattened one level: "output_tokens", "output_token_details.audio_tokens".
FIELD = re.compile(r"[a-z_]{1,48}(\.[a-z_]{1,48})?")
CONVERSATION = re.compile(r"[0-9a-f]{32}")
CONVERSATION_ROUTE = re.compile(r"/api/speech/conversation(?:/([0-9a-f]{32})/end)?")
IDLE = 600  # seconds without a request after which a conversation has ended
PER_DEVICE = 4  # live conversations of one device; a fifth start ends that device's least recent one
UNAVAILABLE = {"error": "Marin cannot check today's spending. Try again shortly.", "code": "marin_usage_unavailable"}


class Refused(Exception):
    """A new conversation is refused: `status` and the JSON `body` of the answer."""

    def __init__(self, status, body):
        super().__init__(body["code"])
        self.status, self.body = status, body


def add_usage(total, value):
    """Add the non-negative int fields of `value` to `total`, keeping at most MAX_FIELDS names; returns `total`."""
    if not isinstance(value, dict):
        return total
    fields = []
    for name, item in value.items():
        fields.extend([(f"{name}.{inner}", count) for inner, count in item.items()] if isinstance(item, dict)
                      else [(name, item)])
    for name, count in fields:
        if (type(count) is int and count >= 0 and isinstance(name, str) and FIELD.fullmatch(name)
                and (name in total or len(total) < MAX_FIELDS)):
            total[name] = total.get(name, 0) + count
    return total


class UsageTally:
    """The provider socket. Each `response.done` it passes on unchanged also sends its usage to the relay.

    The frame goes out the moment the provider reports it, before that passage's audio, so a session the relay
    ends early (client gone, revoked, timed out) has already received the usage of every finished response.
    """

    def __init__(self, ws, channel):
        self.ws, self.channel = ws, channel

    def send(self, message):
        return self.ws.send(message)

    def recv(self, **kwargs):
        raw = self.ws.recv(**kwargs)
        try:
            event = json.loads(raw)
            used = add_usage({}, event["response"].get("usage")) if event.get("type") == "response.done" else {}
        except (AttributeError, KeyError, TypeError, ValueError):
            used = {}  # render reads the same event and reports what is wrong with it
        if used:
            self.channel.sendall(frame({"usage": used}))
        return raw


def frame(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode() + b"\n"


@contextmanager
def drained(relay, buffer, usage):
    """On leaving, add the usage frames still queued on `relay` (and unread in `buffer`) to `usage`.

    Why: the relay stops reading when it ends a session itself; frames already sent would be lost.
    What: reads what is waiting without blocking, at most 1 MiB, and keeps only {"usage": ...} lines. Each
    frame is read once: the relay's loop deletes a line from `buffer` before it handles it.
    """
    try:
        yield
    finally:
        try:
            relay.setblocking(False)
            while len(buffer) < 1024 * 1024 and (packet := relay.recv(65536)):
                buffer.extend(packet)
        except OSError:
            pass  # nothing more is waiting, or the worker is gone
        for raw in bytes(buffer).split(b"\n"):
            try:
                event = json.loads(raw)
            except (RecursionError, ValueError):
                continue  # an unfinished last line
            if isinstance(event, dict) and "usage" in event:
                add_usage(usage, event["usage"])


def count_use(handler, audio_bytes, usage):
    """Add one session to the server's `marin_usage` ledger, if it has one; a failure to count ends nothing.

    Seconds are audio_bytes / 48000 (24 kHz, 16 bit): inserted pauses count, refused passages do not.
    """
    ledger = getattr(handler.server, "marin_usage", None)
    if ledger is None:
        return
    conversation = getattr(handler, "marin_conversation", None)
    try:
        ledger.record(audio_bytes / 48000, usage)
        if isinstance(conversation, str):
            ledger.keep(conversation, device(handler))  # #14837: the idle time starts when the answer ends
    except (OSError, RecursionError, ValueError) as error:  # #14837: a deep JSON file must not skip the reap
        try:
            sys.stderr.write(f"speech usage not recorded: {type(error).__name__}\n")
            sys.stderr.flush()
        except (AttributeError, OSError, ValueError):
            pass  # no usable stderr


def number(value, low):
    """`value` when it is a finite int or float of at least `low`, else ValueError."""
    if type(value) not in (int, float) or not math.isfinite(value) or value < low:
        raise ValueError("Invalid number")
    return value


class Ledger:
    """The usage totals in `folder`; `today` is the clock, a callable returning a date."""

    def __init__(self, folder, today=datetime.date.today, clock=time.time):
        self.folder = Path(folder)
        self.path = self.folder / LEDGER
        self.today, self.clock = today, clock
        # The live conversations this process has seen: running ones go on while the file is unreadable.
        self.live, self.memory = {}, threading.Lock()
        # #14837: use whose save failed; added at the next save, and new requests are refused until then.
        self.unsaved = {"sessions": 0, "seconds": 0, "usage": {}}

    def lock(self):
        self.folder.mkdir(parents=True, mode=0o700, exist_ok=True)
        handle = open(os.open(self.folder / (LEDGER + ".lock"), os.O_RDWR | os.O_CREAT, 0o600), "r+b")
        fcntl.flock(handle, fcntl.LOCK_EX)
        return handle  # closing it releases the lock

    def load(self):
        """The stored days, `{}` when there is no file yet; ValueError when the file is not a ledger."""
        return self.read()["days"]

    def read(self):
        """The whole file: {"days": ..., "conversations": {id: {"device", "last"}}}; ValueError when damaged."""
        try:
            data = json.loads(self.path.read_text())
        except FileNotFoundError:
            return {"days": {}, "conversations": {}}
        # #14837: a damaged file is reported, never replaced by an empty count.
        if not isinstance(data, dict) or data.get("version") != 1 or not isinstance(data.get("days"), dict):
            raise ValueError("Unreadable usage file")
        for day in data["days"].values():
            if not (isinstance(day, dict) and type(day.get("sessions")) is int and isinstance(day.get("usage"), dict)
                    and all(type(n) is int for n in day["usage"].values())):
                raise ValueError("Unreadable usage file")
            number(day.get("seconds"), 0)
        conversations = data.get("conversations", {})
        if not isinstance(conversations, dict) or not all(
                CONVERSATION.fullmatch(name) and isinstance(item, dict) and isinstance(item.get("device"), str)
                and type(item.get("last")) in (int, float) for name, item in conversations.items()):
            raise ValueError("Unreadable usage file")
        return {"days": data["days"], "conversations": conversations}

    def write(self, days, conversations):
        fd, temp = tempfile.mkstemp(dir=self.folder, prefix=".marin-usage-", suffix=".tmp")
        try:
            with open(fd, "w") as out:
                json.dump({"version": 1, "days": days, "conversations": conversations}, out,
                          separators=(",", ":"), sort_keys=True)
                out.flush()
                os.fsync(out.fileno())
            os.replace(temp, self.path)
        except BaseException:
            Path(temp).unlink(missing_ok=True)
            raise

    def record(self, seconds, usage):
        """Add one session of `seconds` spoken and its `usage` numbers to today's total.

        Precondition: `seconds` is finite and not negative; `usage` maps field names to ints.
        Postcondition: today's `sessions` grew by one and `seconds` by `seconds`, plus any `unsaved` use, which
        is then zero; at most MAX_DAYS days remain. When the file cannot be read or saved, the session is added
        to `unsaved` instead and the error is raised: the cost is never dropped.
        """
        number(seconds, 0)
        if not isinstance(usage, dict) or any(type(n) is not int or n < 0 for n in usage.values()):
            raise ValueError("Invalid usage")
        with self.memory:
            self.unsaved["sessions"] += 1
            self.unsaved["seconds"] += seconds
            add_usage(self.unsaved["usage"], usage)
        self.save()

    def save(self):
        """Add the `unsaved` use to today's total in the file; on success `unsaved` is zero, else it is kept."""
        with self.lock():
            with self.memory:
                pending = {"sessions": self.unsaved["sessions"], "seconds": self.unsaved["seconds"],
                           "usage": dict(self.unsaved["usage"])}
            if not pending["sessions"]:
                return
            state = self.read()
            days = state["days"]
            day = days.setdefault(self.today().isoformat(), {"sessions": 0, "seconds": 0, "usage": {}})
            day["sessions"] += pending["sessions"]
            day["seconds"] += pending["seconds"]
            for name, count in pending["usage"].items():
                if name in day["usage"] or len(day["usage"]) < MAX_FIELDS:
                    day["usage"][name] = day["usage"].get(name, 0) + count
            self.write({name: days[name] for name in sorted(days)[-MAX_DAYS:]}, state["conversations"])
            with self.memory:  # only this process adds to `unsaved`, and never under the file lock
                self.unsaved["sessions"] -= pending["sessions"]
                self.unsaved["seconds"] -= pending["seconds"]
                for name, count in pending["usage"].items():
                    self.unsaved["usage"][name] -= count
                    if not self.unsaved["usage"][name]:
                        del self.unsaved["usage"][name]

    def current(self, state, now):
        """The conversations of `state` that had a request in the last IDLE seconds."""
        return {name: item for name, item in state["conversations"].items() if abs(now - item["last"]) < IDLE}

    def check_new(self):
        """Raise Refused when today's estimated spend reached the limit; OSError or ValueError when it is unknown.

        The limit is OWNER_LIMIT_USD unless SETTINGS names one; a damaged or unreadable SETTINGS raises, so it
        never means no limit. Only an explicit null reads nothing more and refuses nothing.
        With a limit, use whose save failed is saved first; while that fails, every new request is refused.
        """
        settings = self.settings()
        limit = settings["spend_limit_usd"]
        if limit is None:
            return
        self.save()  # #14837: an unsavable count refuses new requests, never admits them below a stale total
        today = self.today()  # one reading: the day counted and the reset named are the same day
        with self.lock():
            day = self.load().get(today.isoformat(), {"seconds": 0})
        spent = round(day["seconds"] / 60 * settings["price_per_minute_usd"], 4)
        if spent >= limit:
            # The next local midnight, with this host's offset.
            resets = datetime.datetime.combine(today + datetime.timedelta(days=1), datetime.time())
            raise Refused(429, {"error": f"Marin reached today's limit of ${limit:.2f}. New conversations start "
                                         "again after midnight.", "code": "marin_daily_limit",
                                "spent_today_usd": spent, "limit_usd": limit,
                                "resets_at": resets.astimezone().isoformat(timespec="seconds")})

    def start(self, device):
        """A new conversation id for `device`, or Refused above the limit; OSError or ValueError when unknown.

        Postcondition: the id is 32 random hex digits, not live before, kept in the file with `device` and now.
        """
        self.check_new()
        now = self.clock()
        with self.lock():
            state = self.read()
            conversations = self.current(state, now)
            mine = sorted((item["last"], name) for name, item in conversations.items() if item["device"] == device)
            for _, name in mine[:max(0, len(mine) - PER_DEVICE + 1)]:
                del conversations[name]
            # 128 random bits: an id is never issued twice.
            while (conversation := secrets.token_hex(16)) in conversations:
                pass
            conversations[conversation] = {"device": device, "last": now}
            self.write(state["days"], conversations)
        with self.memory:
            self.live = {name: dict(item) for name, item in conversations.items()}
        return conversation

    def keep(self, conversation, device):
        """Note a request of a live `conversation` of `device` now; whether it is live. Ends no conversation.

        While the file is unreadable or unsavable, a conversation this process saw live is still live; any
        other id raises the file's error.
        """
        now = self.clock()
        with self.memory:
            item = self.live.get(conversation)
            remembered = item is not None and item["device"] == device and abs(now - item["last"]) < IDLE
            if remembered:
                item["last"] = now
        try:
            with self.lock():
                state = self.read()
                conversations = self.current(state, now)
                item = conversations.get(conversation)
                if item is None or item["device"] != device:
                    return False
                item["last"] = now
                self.write(state["days"], conversations)
        except (OSError, RecursionError, ValueError):
            if remembered:
                return True  # #14837: a running conversation finishes while the count is unreadable
            raise
        with self.memory:
            self.live[conversation] = dict(item)
        return True

    def admit(self, conversation, device):
        """Let one speech request go on (True: its conversation is live), or raise Refused.

        Why: a running conversation finishes; only a new one is checked against the limit (owner rule, #14837).
        What: a live id of `device` is never refused, also while the file is unreadable (`keep`). No id, an
        unknown, ended or idle id, or another device's id is a new start: `check_new`, which reads the file
        again and raises its error when the limit is set.
        """
        if conversation is not None:
            try:
                if self.keep(conversation, device):
                    return True
            except (OSError, RecursionError, ValueError):
                pass  # not a live conversation of this process; checked as a new start below
        self.check_new()
        return False

    def end(self, conversation, device):
        """End `conversation` if it is a live one of `device`; any other id is left as it is."""
        with self.memory:
            if self.live.get(conversation, {}).get("device") == device:
                del self.live[conversation]
        with self.lock():
            state = self.read()
            conversations = self.current(state, self.clock())
            if conversations.get(conversation, {}).get("device") == device:
                del conversations[conversation]
            self.write(state["days"], conversations)

    def settings(self):
        """The price and the limit, from SETTINGS beside the ledger; DEFAULTS (the owner's limit) when there is no
        such file. ValueError or OSError when the file is damaged or unreadable."""
        try:
            value = json.loads((self.folder / SETTINGS).read_text())
        except FileNotFoundError:
            return dict(DEFAULTS)
        if not isinstance(value, dict) or value.keys() - DEFAULTS.keys():
            raise ValueError("Unknown usage setting")
        value = DEFAULTS | value
        number(value["price_per_minute_usd"], 0)
        if value["spend_limit_usd"] is not None:
            number(value["spend_limit_usd"], 0)
        return value

    def report(self):
        """Today's and this month's totals, each with an estimated cost, and whether today's limit is reached.

        The cost is delivered seconds times the price. Passages the provider spoke but the check refused add
        no seconds, so it reads low then; the `usage` numbers include them. Use whose save failed counts in
        today's totals, as in `check_new`.
        """
        settings, today = self.settings(), self.today()
        with self.lock():
            days = self.load()
        with self.memory:
            if self.unsaved["sessions"]:
                saved = days.get(today.isoformat(), {"sessions": 0, "seconds": 0, "usage": {}})
                usage = dict(saved["usage"])
                for name, count in self.unsaved["usage"].items():
                    usage[name] = usage.get(name, 0) + count
                days[today.isoformat()] = {"sessions": saved["sessions"] + self.unsaved["sessions"],
                                           "seconds": saved["seconds"] + self.unsaved["seconds"], "usage": usage}
        price, limit = settings["price_per_minute_usd"], settings["spend_limit_usd"]

        def total(prefix):
            found = [day for name, day in days.items() if name.startswith(prefix)]
            seconds = sum(day["seconds"] for day in found)
            usage = {}
            for day in found:
                for name, count in day["usage"].items():
                    usage[name] = usage.get(name, 0) + count
            return {"sessions": sum(day["sessions"] for day in found), "seconds": round(seconds, 3),
                    "usage": usage, "estimated_usd": round(seconds / 60 * price, 4)}

        month, day = total(today.strftime("%Y-%m-")), total(today.isoformat())
        # #14837: a daily limit; above it `check_new` refuses new conversations. An explicit null never reports reached.
        reached = limit is not None and day["estimated_usd"] >= limit
        return {"today": {"date": today.isoformat(), **day}, "month": {"month": today.strftime("%Y-%m"), **month},
                "price_per_minute_usd": price, "spend_limit_usd": limit, "limit_usd": limit, "limit_reached": reached}


def matches(command, path):
    return command == "GET" and path == ROUTE


def serve(handler):
    """GET /api/speech/usage: signed and bodiless, like GET /api/speech/controls."""
    status = handler.authenticate_empty()
    if status != 200:
        return handler.send_error(status)
    try:
        body = frame(handler.server.marin_usage.report())
    except (OSError, RecursionError, ValueError):
        return handler.send_error(503)
    send(handler, 200, body)


def send(handler, code, body):
    handler.send_response(code)
    handler.send_header("Content-Type", "application/json")
    handler.send_header("Cache-Control", "no-store")
    handler.send_header("Content-Length", str(len(body)))
    handler.end_headers()
    handler.wfile.write(body)


def device(handler):
    """The paired device of `handler`'s request: `marin_device()` where the gateway has it, else the Mac itself."""
    method = getattr(handler, "marin_device", None)
    return method() if callable(method) else "mac"


def admit(handler, conversation):
    """None when a speech request may go on, else the (status, body) of its refusal (#14837).

    A value that is no conversation id is an unknown id. A server without a ledger refuses nothing.
    """
    ledger = getattr(handler.server, "marin_usage", None)
    if ledger is None:
        return None
    if not (isinstance(conversation, str) and CONVERSATION.fullmatch(conversation)):
        conversation = None
    try:
        # Set on every request: a keep-alive handler must not carry an earlier request's conversation.
        handler.marin_conversation = None
        if ledger.admit(conversation, device(handler)) is True:
            handler.marin_conversation = conversation
    except Refused as refusal:
        return refusal.status, refusal.body
    except (OSError, RecursionError, ValueError):
        return 503, UNAVAILABLE
    return None


def conversation_route(command, path):
    """The match of POST /api/speech/conversation (group 1 None) or .../<id>/end, else None."""
    return CONVERSATION_ROUTE.fullmatch(path) if command == "POST" else None


def serve_conversation(handler, ending):
    """Start a Marin conversation ({id, expires_after_idle_s}, or a refusal), or end `ending`: signed, bodiless."""
    status = handler.authenticate_empty()
    if status != 200:
        return handler.send_error(status)
    ledger = handler.server.marin_usage
    try:
        if ending is not None:
            ledger.end(ending, device(handler))
            handler.send_response(204)
            handler.send_header("Cache-Control", "no-store")
            handler.end_headers()
            return
        code, body = 200, {"id": ledger.start(device(handler)), "expires_after_idle_s": IDLE}
    except Refused as refusal:
        code, body = refusal.status, refusal.body
    except (OSError, RecursionError, ValueError):
        code, body = 503, UNAVAILABLE
    send(handler, code, frame(body))
