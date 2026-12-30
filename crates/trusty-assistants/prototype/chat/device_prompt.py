"""The Converse body of a device-signed turn, and its turn-log line.

Why: in a device turn the phone calls Bedrock itself with a request the Mac
signed, so the Mac must author the exact body: the assistant's system prompt,
the thread's replay window and the question, with no ``toolConfig``. The ask
daemon (Rust) builds the same parts for an ordinary turn but exposes none of
them, so this module rebuilds them from the assistant's home on disk.
What:

- ``system_prompt`` is the Rust ``prompt_offering`` text for a turn that is
  offered no tool (``instructions.md``, the primary-OKG line and the fixed
  no-tool passages, copied from ``src/ask/prompt.rs``), then the date line in
  the profile time zone (``current_time_line`` / ``prompt_now``). It leaves
  out the skills block, the saved-state block and the recall block.
- ``replay`` reads ``<home>/stores/ask-turns.jsonl`` under the log's own
  ``flock``, keeps the lines of one ``thread_key`` and cuts them with the
  Rust ``replay_window`` rule and the home's ``[ask]`` limits.
- ``converse_body`` is the exact JSON bytes the Mac signs.
- ``append_turn`` adds one ``TurnRecord`` line with ``origin``
  ``device-reported``: one ``write`` on an ``O_APPEND`` handle under an
  exclusive ``flock``, then ``fsync``; a log whose last byte is not a newline
  is refused (``PromptError``) and left untouched, the same protocol as the Rust
  ``TurnLog::append``. ``origin`` is the one field both Rust readers accept
  with any string value (``deny_unknown_fields`` refuses any new field).
Test: ``test_device_turn.PromptTests``, ``test_device_turn.TurnLogTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import datetime as dt
import fcntl
import json
import os
import re
import tomllib
import zoneinfo
from pathlib import Path
from typing import Any, Optional

TURN_LOG = Path("stores") / "ask-turns.jsonl"
TURN_FILES_LOG = Path("stores") / "ask-turn-files.jsonl"  # Rust attachments_notes (#14330)
MAX_TURN_FILES_READ = 1024 * 1024
MAX_FILES_PER_TURN = 5
DEVICE_ORIGIN = "device-reported"
MAX_INSTRUCTIONS_BYTES = 256 * 1024
DEFAULT_MAX_REPLAY_TURNS = 20  # src/ask/config.rs
DEFAULT_MAX_REPLAY_CHARS = 48_000  # src/ask/config.rs
PROFILE_PATH = Path.home() / ".trusty-agents" / "user.toml"

# src/ask/prompt.rs `prompt_offering` with no tool offered, after the OKG line.
NO_TOOL_PASSAGES = (
    "Your tools are read-only: you cannot run commands, change files or send messages.\n"
    "Earlier turns are a record of what was said then, not current state. To report anything "
    "a tool reads (tasks, messages, files, calendars), call that tool in this turn and quote "
    "only what it returns; if you cannot call it, say you cannot read live state.\n"
    "You cannot create or save a file of any kind, and you cannot edit an existing file. "
    "Asked for one, give what you can of it inline in your reply and say you cannot save "
    "it. "
    "Never link a file under the OKG's `sources/` as the result: those are read-only "
    "ingested copies.\n"
    "Name as a source only a document, file or URL a tool returned in this turn. A fact the "
    "user stated or corrected in this conversation is credited to that message, never to a "
    "document.\n"
    "When the user asks for something that needs a dedicated tool you do not have (for "
    "example live train times), say plainly 'I have no tool for that' before offering "
    "alternatives. A web search is not a substitute for live data.\n"
)
# src/ask/prompt.rs `SCHEDULE_BLOCK`, verbatim.
# #13920: an edit is a new proposal and the owner deletes the old task; keep prompt.rs in step.
SCHEDULE_BLOCK = (
    "When the owner asks you to schedule something (a reminder, a "
    "recurring check, a task at a set time), end your reply with one fenced block whose info "
    "string is `schedule`, holding one JSON object: {\"instruction\": the task in the owner's "
    "words, \"rule\": the schedule, \"title\": an optional short name}. The rule is one of "
    "{\"kind\": \"once\", \"at\": \"YYYY-MM-DDTHH:MM\"}, {\"kind\": \"every\", \"secs\": "
    "whole minutes in seconds}, {\"kind\": \"hourly\"}, {\"kind\": \"daily\", \"at\": "
    "\"HH:MM\"}, {\"kind\": \"weekly\", \"weekday\": \"mon\", \"at\": \"HH:MM\"} or "
    "{\"kind\": \"monthly\", \"day\": 1, \"at\": \"HH:MM\"}. Times are the owner's local "
    "time, with no zone in the block, unless the owner names a time zone. Then add a top-level "
    "\"tz\" with its IANA name, such as \"UTC\" or \"America/New_York\", and write the day and "
    "time in that zone as the owner gave them, never converted. Your reply states the same "
    "time and zone as the block. A zone with no such name (an offset such as UTC+5, or one "
    "you do not know) cannot be scheduled: say so, write no block, and never use another zone "
    "instead. A weekly rule takes one weekday; for several days, say that "
    "is not supported yet and write no block. The block only proposes the task: say it is "
    "scheduled only once the owner confirms it. Write no block unless the owner asked to "
    "schedule something, and never more than one. You cannot change a scheduled task. To "
    "edit one, propose a new one and ask the owner to delete the old one.\n"
)


class PromptError(Exception):
    """The home cannot give a prompt or a replay; ``str()`` names the file, never its content."""


def read_instructions(home: Path) -> str:
    """``<home>/instructions.md`` under the Rust ``read_instructions`` rules: a regular, UTF-8, non-blank file."""
    path = home / "instructions.md"
    try:
        if not path.is_file():
            raise PromptError(f"{path.name} is missing or not a regular file")
        raw = path.read_bytes()
    except OSError as e:
        raise PromptError(f"{path.name} is unreadable: {type(e).__name__}") from None
    if len(raw) > MAX_INSTRUCTIONS_BYTES:
        raise PromptError(f"{path.name} is over {MAX_INSTRUCTIONS_BYTES} bytes")
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        raise PromptError(f"{path.name} is not UTF-8") from None
    if not text.strip():
        raise PromptError(f"{path.name} is blank")
    return text


def profile_now(utc_now: dt.datetime, profile: Optional[Path] = None) -> dt.datetime:
    """``utc_now`` in the profile's ``timezone`` (``~/.trusty-agents/user.toml``), else host-local (Rust ``prompt_now``)."""
    try:
        zone = tomllib.loads((profile or PROFILE_PATH).read_text("utf-8")).get("timezone")
        if isinstance(zone, str) and zone.strip():
            return utc_now.astimezone(zoneinfo.ZoneInfo(zone.strip()))
    except (OSError, ValueError, zoneinfo.ZoneInfoNotFoundError):
        pass
    return utc_now.astimezone()


def time_line(now: dt.datetime) -> str:
    """Rust ``current_time_line``: weekday, date, time and UTC offset, then the relative-date rule."""
    off = now.strftime("%z")  # +hhmm
    return (f"Current date and time: {now.strftime('%A, %Y-%m-%d %H:%M')} (UTC{off[:3]}:{off[3:]}). "
            "Resolve today, tomorrow, this week and other relative dates from it, never from memory.")


def system_prompt(home: Path, aid: str, utc_now: dt.datetime, profile: Optional[Path] = None) -> str:
    """The no-tool system prompt of ``aid`` (module doc lists what it leaves out)."""
    head = (f"{read_instructions(home).rstrip()}\n\n---\n"
            f"Primary OKG: your knowledge graph is the store `okg://{aid}` at `{home / 'okg'}` "
            f"(search index `{aid}-okg`).\n")
    return head + NO_TOOL_PASSAGES + SCHEDULE_BLOCK + "\n" + time_line(profile_now(utc_now, profile))


def replay_limits(home: Path) -> tuple[int, int]:
    """``[ask] max_replay_turns`` and ``max_replay_chars`` from ``config.toml``, else the Rust defaults."""
    try:
        ask = tomllib.loads((home / "config.toml").read_text("utf-8")).get("ask") or {}
    except FileNotFoundError:
        ask = {}
    except (OSError, ValueError) as e:
        raise PromptError(f"config.toml is unreadable: {type(e).__name__}") from None
    turns, chars = ask.get("max_replay_turns"), ask.get("max_replay_chars")
    return (turns if isinstance(turns, int) else DEFAULT_MAX_REPLAY_TURNS,
            chars if isinstance(chars, int) else DEFAULT_MAX_REPLAY_CHARS)


def file_lines(turn: dict[str, Any]) -> str:
    """Rust ``attachment_lines`` (#14330): one line for each file ``turn`` had, never its content.

    Test: ``test_ask_attachments.DeviceReplayTests``.
    """
    lines = []
    for note in turn.get("files") or []:
        if not isinstance(note, dict) or not isinstance(note.get("bytes"), int):
            continue
        name = re.sub(r"[^A-Za-z0-9._-]", "_", str(note.get("name", ""))[:64])
        kind = note.get("media_type")
        kind = kind if kind in ("image/png", "image/jpeg", "image/webp", "text/plain") else "file"
        lines.append(f"\n[earlier file: {name}, {kind}, {note['bytes']} bytes; content not included]")
    return "".join(lines)


def replay_window(turns: list[dict[str, Any]], max_turns: int, max_chars: int) -> list[dict[str, Any]]:
    """Rust ``replay_window``: the newest turns whose question and answer characters fit both limits."""
    chars = kept = 0
    for turn in reversed(turns):
        if kept == max_turns:
            break
        chars += len(turn["question"]) + len(turn["answer"]) + len(file_lines(turn))
        if chars > max_chars:
            break
        kept += 1
    return turns[len(turns) - kept:]


def file_notes(home: Path) -> dict[str, list[Any]]:
    """Rust ``attachments_notes::fill`` (#14330): the file notes of earlier turns, by turn id.

    What: a file that is absent, unreadable, not a regular file or has bad lines costs only those
    notes; it never fails a turn. Test: ``test_ask_attachments.DeviceReplayTests``.
    """
    try:
        fd = os.open(home / TURN_FILES_LOG, os.O_RDONLY | os.O_NONBLOCK | getattr(os, "O_NOFOLLOW", 0))
        with os.fdopen(fd, "rb") as f:
            f.seek(max(0, os.fstat(fd).st_size - MAX_TURN_FILES_READ))
            raw = f.read(MAX_TURN_FILES_READ)
    except OSError:
        return {}
    notes: dict[str, list[Any]] = {}
    for line in raw.split(b"\n"):
        try:
            rec = json.loads(line)
        except ValueError:
            continue
        if isinstance(rec, dict) and isinstance(rec.get("turn_id"), str) and isinstance(rec.get("files"), list):
            notes[rec["turn_id"]] = rec["files"][:MAX_FILES_PER_TURN]
    return notes


def replay(home: Path, thread_key: str) -> list[dict[str, Any]]:
    """The replay window of ``thread_key``'s logged turns, oldest first."""
    path = home / TURN_LOG
    try:
        with open(path, "rb") as f:
            fcntl.flock(f, fcntl.LOCK_SH)  # the Rust writer holds LOCK_EX while it appends or recovers
            raw = f.read()
    except FileNotFoundError:
        return []
    except OSError as e:
        raise PromptError(f"the turn log is unreadable: {type(e).__name__}") from None
    turns = []
    notes = file_notes(home)
    for line in raw.split(b"\n"):
        if not line.strip():
            continue
        try:
            rec = json.loads(line)
        except ValueError:
            continue  # a partial last line: the Rust loader quarantines it on its next ask
        if isinstance(rec, dict) and rec.get("thread_key") == thread_key \
                and isinstance(rec.get("question"), str) and isinstance(rec.get("answer"), str):
            rec["files"] = notes.get(rec["turn_id"], []) if isinstance(rec.get("turn_id"), str) else []
            turns.append(rec)
    return replay_window(turns, *replay_limits(home))


def converse_body(system: str, window: list[dict[str, Any]], question: str, max_tokens: int) -> bytes:
    """The exact Converse request bytes: system, replayed turns, the question; never ``toolConfig``."""
    messages: list[dict[str, Any]] = []
    for turn in window:
        messages.append({"role": "user", "content": [{"text": turn["question"] + file_lines(turn)}]})
        messages.append({"role": "assistant", "content": [{"text": turn["answer"]}]})
    messages.append({"role": "user", "content": [{"text": question}]})
    body = {"system": [{"text": system}], "messages": messages, "inferenceConfig": {"maxTokens": max_tokens}}
    return json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def append_turn(home: Path, question: str, answer: str, thread_key: str, asked_at: str) -> None:
    """Append one device-reported ``TurnRecord`` line (field order as the Rust serializer writes it)."""
    record = {"v": 1, "at": dt.datetime.now(dt.timezone.utc).isoformat(), "asked_at": asked_at,
              "question": question, "answer": answer, "thread_key": thread_key, "origin": DEVICE_ORIGIN}
    line = (json.dumps(record, ensure_ascii=False, separators=(",", ":")) + "\n").encode("utf-8")
    if not home.is_dir():
        raise PromptError("the assistant home does not exist")
    (home / TURN_LOG).parent.mkdir(exist_ok=True)
    fd = os.open(home / TURN_LOG, os.O_RDWR | os.O_APPEND | os.O_CREAT, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)  # the lock the Rust `load` and `append` take
        # A partial last line (a crash mid-append) would swallow this line and make the
        # Rust loader refuse every later ask; leave the log for its own recovery instead.
        end = os.lseek(fd, 0, os.SEEK_END)
        if end and os.pread(fd, 1, end - 1) != b"\n":
            raise PromptError("the turn log ends in a partial line")
        while line:  # Rust `write_all`; one write in practice
            line = line[os.write(fd, line):]
        os.fsync(fd)
    finally:
        os.close(fd)
