"""Marin speech use per day and month, kept beside the gateway's state (#14837).

Why: every client speaks through a gateway, so one count there covers them all.
What: the speech worker sends the provider's `usage` numbers of each response to the relay as a
{"usage": ...} frame (`UsageTally`), which the relay never forwards. `count_use` adds each session (seconds spoken, those
numbers) to a per-day total in `marin-usage.json` through `Ledger`. Neither holds audio or text. Both gateway
processes write the same file under an flock; each write replaces the file whole. `serve` answers the signed
GET /api/speech/usage. marin_speech imports this module, so it imports nothing from there.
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
import sys
import tempfile

LEDGER = "marin-usage.json"
SETTINGS = "marin-usage-settings.json"
ROUTE = "/api/speech/usage"
MAX_DAYS = 400  # bounds the file; a month total needs at most 31 of them
MAX_FIELDS = 32
# USD per spoken minute. #14837: no source for it is cited in this repository; it is the setting
# `price_per_minute_usd` in SETTINGS.
PRICE_PER_MINUTE = 0.024
DEFAULTS = {"price_per_minute_usd": PRICE_PER_MINUTE, "spend_limit_usd": None}
# A usage field name, flattened one level: "output_tokens", "output_token_details.audio_tokens".
FIELD = re.compile(r"[a-z_]{1,48}(\.[a-z_]{1,48})?")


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
    try:
        ledger.record(audio_bytes / 48000, usage)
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

    def __init__(self, folder, today=datetime.date.today):
        self.folder = Path(folder)
        self.path = self.folder / LEDGER
        self.today = today

    def lock(self):
        self.folder.mkdir(parents=True, mode=0o700, exist_ok=True)
        handle = open(os.open(self.folder / (LEDGER + ".lock"), os.O_RDWR | os.O_CREAT, 0o600), "r+b")
        fcntl.flock(handle, fcntl.LOCK_EX)
        return handle  # closing it releases the lock

    def load(self):
        """The stored days, `{}` when there is no file yet; ValueError when the file is not a ledger."""
        try:
            data = json.loads(self.path.read_text())
        except FileNotFoundError:
            return {}
        # #14837: a damaged file is reported, never replaced by an empty count.
        if not isinstance(data, dict) or data.get("version") != 1 or not isinstance(data.get("days"), dict):
            raise ValueError("Unreadable usage file")
        for day in data["days"].values():
            if not (isinstance(day, dict) and type(day.get("sessions")) is int and isinstance(day.get("usage"), dict)
                    and all(type(n) is int for n in day["usage"].values())):
                raise ValueError("Unreadable usage file")
            number(day.get("seconds"), 0)
        return data["days"]

    def write(self, days):
        fd, temp = tempfile.mkstemp(dir=self.folder, prefix=".marin-usage-", suffix=".tmp")
        try:
            with open(fd, "w") as out:
                json.dump({"version": 1, "days": days}, out, separators=(",", ":"), sort_keys=True)
                out.flush()
                os.fsync(out.fileno())
            os.replace(temp, self.path)
        except BaseException:
            Path(temp).unlink(missing_ok=True)
            raise

    def record(self, seconds, usage):
        """Add one session of `seconds` spoken and its `usage` numbers to today's total.

        Precondition: `seconds` is finite and not negative; `usage` maps field names to ints.
        Postcondition: today's `sessions` grew by one and `seconds` by `seconds`; at most MAX_DAYS days remain.
        """
        number(seconds, 0)
        if not isinstance(usage, dict) or any(type(n) is not int or n < 0 for n in usage.values()):
            raise ValueError("Invalid usage")
        with self.lock():
            days = self.load()
            day = days.setdefault(self.today().isoformat(), {"sessions": 0, "seconds": 0, "usage": {}})
            day["sessions"] += 1
            day["seconds"] += seconds
            for name, count in usage.items():
                if name in day["usage"] or len(day["usage"]) < MAX_FIELDS:
                    day["usage"][name] = day["usage"].get(name, 0) + count
            self.write({name: days[name] for name in sorted(days)[-MAX_DAYS:]})

    def settings(self):
        """The price and the limit, from SETTINGS beside the ledger; DEFAULTS when there is no such file."""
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
        """Today's and this month's totals, each with an estimated cost, and whether the monthly limit is reached.

        The cost is delivered seconds times the price. Passages the provider spoke but the check refused add
        no seconds, so it reads low then; the `usage` numbers include them.
        """
        settings, today = self.settings(), self.today()
        with self.lock():
            days = self.load()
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

        month = total(today.strftime("%Y-%m-"))
        # #14837: the limit refuses nothing yet; what happens at the limit is a later owner decision.
        # Unset (null) never reports reached.
        reached = limit is not None and month["estimated_usd"] >= limit
        return {"today": {"date": today.isoformat(), **total(today.isoformat())},
                "month": {"month": today.strftime("%Y-%m"), **month},
                "price_per_minute_usd": price, "spend_limit_usd": limit, "limit_reached": reached}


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
    handler.send_response(200)
    handler.send_header("Content-Type", "application/json")
    handler.send_header("Cache-Control", "no-store")
    handler.send_header("Content-Length", str(len(body)))
    handler.end_headers()
    handler.wfile.write(body)
