"""Signed gateway speech relay and its short-lived, credential-scoped synthesis worker."""
import base64
from contextlib import contextmanager
from functools import lru_cache
import json
import os
from pathlib import Path
import re
import select
import socket
import subprocess
import sys
import threading
import time
import unicodedata

MODEL = "gpt-realtime-2.1-mini"
TM = Path.home() / ".cargo/bin/tm"
SPEECH_KEY = "OPENAI_API_KEY=OPENAI.OPENAI-TRUSTY-ASSISTANTS-SPEECH"
UNAVAILABLE = "Marin is unavailable. Try again shortly."
INTERRUPTED = "Marin’s audio stream was interrupted. Try reading the reply again."
PART_UNSPOKEN = "Marin left out part of this reply. Read it in the chat."


# Synthesis ended without matching audio; `reason` is its log code.
class SpeechFailure(ValueError):
    def __init__(self, message, reason="refused"):
        super().__init__(message)
        self.reason = reason


class SpeechRefused(SpeechFailure):
    """The provider spoke other words than the reply."""


def line(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode() + b"\n"


def passages(text, limit=600):
    """Bound each generation while keeping paragraphs, sentences and words together."""
    text = text.strip()
    offset = 0
    while len(text) - offset > limit:
        window = text[offset:offset + limit]
        split = window.rfind("\n\n")
        if split <= 0:
            endings = list(re.finditer(r"(?<=[.!?。！？])(?<!\bDr\.)\s+", window))
            split = endings[-1].start() if endings else window.rfind(" ")
        if split <= 0:
            split = limit
        yield window[:split]
        offset += split
        while offset < len(text) and text[offset].isspace():
            offset += 1
    if offset < len(text):
        yield text[offset:]


@contextmanager
def provider_connection():
    # Import only in the short-lived worker that has received the speech grant.
    from websockets.exceptions import ConnectionClosed, InvalidHandshake
    from websockets.sync.client import connect

    try:
        with connect("wss://api.openai.com/v1/realtime?model=" + MODEL,
                     additional_headers={"Authorization": "Bearer " + os.environ["OPENAI_API_KEY"]},
                     open_timeout=12, close_timeout=1) as ws:
            if json.loads(ws.recv(timeout=10)).get("type") != "session.created":
                raise SpeechFailure("No realtime session", "provider_error")
            yield ws
    except ConnectionClosed as error:
        raise SpeechFailure("The provider closed the stream", "cut_stream") from error
    except InvalidHandshake as error:
        raise SpeechFailure("The provider refused the connection", "provider_error") from error


def synthesize(text):
    with provider_connection() as ws:
        yield from render(ws, text)


def spoken_words(text):
    return re.findall(r"[^\W_]+", unicodedata.normalize("NFKC", text).casefold().replace("’", "").replace("'", ""))


UNITS = ("zero one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen "
         "sixteen seventeen eighteen nineteen").split()
TENS = "twenty thirty forty fifty sixty seventy eighty ninety".split()
ORDINALS = {"one": "first", "two": "second", "three": "third", "five": "fifth", "eight": "eighth",
            "nine": "ninth", "twelve": "twelfth"}
MONEY = {"dollar": "$", "euro": "€", "cent": "¢"}
# Large, fractional and signed numbers are outside the simple rule.
OUTSIDE = set("million billion trillion dozen half halve quarter minus negative".split())
AMOUNT = re.compile(r"([$€])(0|[1-9][0-9]{0,3})(?:\.([0-9]{2}))?")
PLAIN = re.compile(r"((?:0|[1-9][0-9]{0,3})(?:\.[0-9]+)?)(%?)")
ORDINAL = re.compile(r"([1-9][0-9]{0,3})(?:st|nd|rd|th)")
CLOCK = re.compile(r"([1-9]|1[0-2]):([0-5][0-9])")
AFTERNOON = re.compile(r"\b((?:at|by|until|from|before|after|since) )(1[3-9]|2[0-3])(:[0-5][0-9])"
                       r"(?![\w:]|[-–.,][0-9]| ?[ap]\.?m\b)", re.IGNORECASE)


def cardinals(n):
    """The usual spoken forms of 0 to 9999, with and without "and"."""
    if n < 20:
        return [UNITS[n]]
    if n < 100:
        return [TENS[n // 10 - 2] + (" " + UNITS[n % 10] if n % 10 else "")]
    size, name = (1000, "thousand") if n >= 1000 else (100, "hundred")
    head, rest = f"{UNITS[n // size]} {name}", n % size
    if not rest:
        return [head]
    return [f"{head} {joint}{tail}" for tail in cardinals(rest) for joint in (("", "and ") if rest < 100 else ("",))]


@lru_cache(maxsize=1)
def number_phrases():
    """Map each spoken number to its one value; no phrase has two."""
    known = {words: ("number", str(n)) for n in range(10000) for words in cardinals(n)}
    for n in range(1, 100):
        head, space, last = cardinals(n)[0].rpartition(" ")
        last = ORDINALS.get(last) or (last[:-1] + "ieth" if last.endswith("y") else last + "th")
        known[head + space + last] = ("ordinal", str(n))
    known.update({f"{UNITS[n // 100]} hundred{tail}": ("number", str(n)) for n in range(1100, 2000)
                  for tail in ([f"{joint}{cardinals(n % 100)[0]}" for joint in (" ", " and ")] if n % 100 else [""])})
    # Hours stop at 12 and year pairs start at 13, so "ten thirty" is only a time.
    for first in range(1, 21):
        for second in range(1, 60 if first < 13 else 100):
            words = f"{cardinals(first)[0]} {'oh ' if second < 10 else ''}{cardinals(second)[0]}"
            known[words] = ("time", f"{first}:{second:02}") if first < 13 else ("number", f"{first}{second:02}")
    return known, {word for words in known for word in words.split()} - {"and", "oh"}


def simple_pieces(text):
    """Split into (word or item, whether only a space follows); raise on anything unlisted."""
    known, _ = number_phrases()
    text = " ".join(text.casefold().split())
    text = re.sub(r"(?<=[^\W\d_])[’'](?=[^\W\d_])", "", text)
    text = re.sub(r"\b([ap])\.m\b\.?", r"\1m", text)
    text = re.sub(r"(?<=[0-9])(?=[ap]m\b)", " ", text)
    text = re.sub(r"(?<!\S)([1-9]|1[0-2]):00(?= [ap]m\b)", r"\1", text)
    text = re.sub(r"(?<!\S)eur (?=[0-9])", "€", text).replace("per cent", "percent")
    pieces = []
    for chunk in text.split():
        body = chunk.rstrip(".,!?;:")
        spaced = body == chunk
        if body in ("&", "+"):
            # An item never joins a spoken number: "one hundred & five" is not 105.
            pieces.append((("word", "and" if body == "&" else "plus"), spaced))
        elif clock := CLOCK.fullmatch(body):
            pieces += ([(("number", clock[1]), True), ("oclock", spaced)] if clock[2] == "00"
                       else [(("time", body), spaced)])
        elif amount := AMOUNT.fullmatch(body):
            pieces.append(((amount[1], int(amount[2] + (amount[3] or "00"))), spaced))
        elif plain := PLAIN.fullmatch(body):
            pieces.append((("percent" if plain[2] else "number", plain[1]), spaced))
        elif ordinal := ORDINAL.fullmatch(body):
            pieces.append((("ordinal", ordinal[1]), spaced))
        else:
            words = body.split("-")
            if not all(word.isalpha() for word in words):
                raise ValueError("Not a simple case")
            # "twenty-five" is one number; "five-ten" stays two and is refused.
            pieces += [(word, word in TENS and len(known.get(after, ("", ""))[1]) == 1)
                       for word, after in zip(words, words[1:])] + [(words[-1], spaced)]
    return pieces


def spoken_number(pieces, start):
    """Read the whole run of number words at `start`; return its item and end."""
    known, vocabulary = number_phrases()
    end = start + 1
    while end < len(pieces) and pieces[end - 1][1]:
        word = pieces[end][0]
        joins = word in ("oh", "point") or word == "and" and pieces[end - 1][0] in ("hundred", "thousand")
        if word not in vocabulary and not (joins and pieces[end][1] and end + 1 < len(pieces)
                                           and pieces[end + 1][0] in vocabulary):
            break
        end += 1
    whole, point, decimals = " ".join(word for word, _ in pieces[start:end]).partition(" point ")
    kind, value = known[whole]
    if point:
        digits = [UNITS.index(word) for word in decimals.split()]
        if kind != "number" or max(digits) > 9:
            raise ValueError("Not a simple decimal")
        value += "." + "".join(map(str, digits))
    return (kind, value), end


def with_unit(items, index):
    """Join a number to the percent or money words after it; return the item and its end."""
    (kind, value), spaced = items[index]
    unit = items[index + 1][0][1] if spaced and index + 1 < len(items) else None
    if kind == "number" and unit == "percent":
        return ("percent", value), index + 2
    name = unit if value == "1" else str(unit)[:-1] if str(unit).endswith("s") else None
    if kind != "number" or name not in MONEY or not value.isdecimal():
        return (kind, value), index + 1
    sign, amount, end = MONEY[name], int(value), index + 2
    if sign == "¢":
        # "100 cents" is never a dollar: only 1 to 99 cents are money here.
        return ((sign, amount), end) if 0 < amount < 100 else ((kind, value), index + 1)
    amount *= 100
    rest = end + (items[end:end + 1] == [(("word", "and"), True)])
    if amount and items[end - 1][1] and [item for item, _ in items[rest + 1:rest + 2]] in (
            [("word", "cent")], [("word", "cents")]):
        (kind, cents), spaced = items[rest]
        if kind == "number" and spaced and cents.isdecimal() and 0 < int(cents) < 100:
            return (sign, amount + int(cents)), rest + 2
    return (sign, amount), end


def simple_form(text):
    """The words and number values of `text`; raise unless every number is a simple, separate one."""
    pieces, vocabulary = simple_pieces(text), number_phrases()[1]
    items, index = [], 0
    while index < len(pieces):
        word, end = pieces[index][0], index + 1
        if word in vocabulary:
            word, end = spoken_number(pieces, index)
        elif isinstance(word, str):
            if {word, word.removesuffix("s")} & OUTSIDE or word.removesuffix("s") in vocabulary:
                raise ValueError("Not a simple number")
            word = ("word", word)
        items.append((word, pieces[end - 1][1]))
        index = end
    form, index = [], 0
    while index < len(items):
        item, index = with_unit(items, index)
        if form and "word" not in (item[0], form[-1][0]):
            raise ValueError("Two numbers without a word between them")
        form.append(item)
    if any(sign == "€" or name in ("euro", "euros", "eur") for sign, name in form):
        return form  # here "50 cents" may be euro cents, so it is not "$0.50"
    return [("$", item[1]) if item[0] == "¢" else item for item in form]


def same_speech(text, transcript):
    """Whether the transcript speaks `text`: the same words, or the same simple numbers.

    Why: the provider writes "$5" as "five dollars"; a wrong accept is worse than a refusal (#14217).
    What: equal `spoken_words`, else equal `simple_form`; an undecided simple form is not equal.
    Test: `test_new_accepts_have_equal_values`, `test_listed_cases`, `test_exception_is_not_equal`
    """
    if spoken_words(transcript) == spoken_words(text):
        return True
    try:
        return simple_form(transcript) == simple_form(text)
    except Exception:
        return False


# "1,250" as "1250"; a list, a decimal comma or a larger number stays as it is.
def ungrouped(text):
    return re.sub(r"(?<![\w.,])([1-9]),([0-9]{3})(?!\w|,[0-9])", r"\1\2", text)


# Why: a correct reading of "at 14:00" was refused (#14217).
# What: writes out the few forms with one certain reading: the label of a web link, "Dr." before a name but
# not after one ("Elm Dr."), and 13:00 to 23:59 after a word that makes it a time (not "16:10" as a ratio).
# Test: `test_certain_readings`, `test_uncertain_readings_are_refused`
def certain_form(passage):
    text = re.sub(r"(?<!!)\[([^\[\]]+)\]\(https?://[^\s()]+\)", r"\1", passage)
    text = re.sub(r"(^|[,;:.!?] |(?<!\w)[a-z]+ )Dr\.(?= [A-Z])", r"\1Doctor", text)
    return AFTERNOON.sub(lambda time: f"{time[1]}{int(time[2]) - 12}{time[3]} pm", text)


# Whether the transcript speaks `passage`, as written or in its certain form.
def same_reading(passage, transcript):
    return same_speech(passage, transcript) or same_speech(ungrouped(certain_form(passage)), ungrouped(transcript))


def speech_passages(text):
    # Verify a short opening phrase first. Subsequent passages can be longer
    # because the phone is already playing the opening audio.
    text = text.strip()
    if not text:
        return
    boundary = re.search(r"[.!?。！？,;:](?<!\bDr\.)(?=\s)", text[:80])
    if boundary:
        end = boundary.end()
    elif len(text) > 80:
        end = text.rfind(" ", 0, 80)
        if end <= 0:
            end = 80
    else:
        end = len(text)
    yield text[:end]
    yield from passages(text[end:], limit=240)


# Why: one refused passage ended the whole request after its first clause (#14217).
# What: yields audio frames in order, and {"skipped": n} where n refused passages are left out. A passage gets one
# more try first. Nothing is yielded before there is audio. `SpeechRefused` is raised when no audio follows the
# last refusal, so a missing end is never silent.
# Test: `test_refused_passage_does_not_end_the_request`, `test_refused_last_passage_ends_with_an_error`
def render(ws, text):
    produced, skipped = False, 0
    for passage in speech_passages(text):
        if not spoken_words(passage):
            continue
        audio = render_passage(ws, passage) or render_passage(ws, passage)
        if audio is None:
            skipped += 1
            if produced:
                yield {"skipped": 1}
            continue
        if skipped and not produced:
            yield {"skipped": skipped}
        produced, skipped = True, 0
        for start in range(0, len(audio), 8192):
            yield {"audio": base64.b64encode(audio[start:start + 8192]).decode("ascii")}
    if skipped:
        raise SpeechRefused("Speech did not match the reply")


def render_passage(ws, passage):
    ws.send(json.dumps({"type": "response.create", "response": {
        "conversation": "none", "output_modalities": ["audio"], "max_output_tokens": 4096,
        "audio": {"output": {"voice": "marin", "format": {"type": "audio/pcm", "rate": 24000}}},
        "instructions": "Speak exactly the supplied text, from its first word to its last.",
        "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": passage}]}],
    }}))
    # Audio deltas have no word boundaries. Release a short passage only once
    # the provider confirms the words associated with that same audio output.
    audio = bytearray()
    deadline = time.monotonic() + 120
    while True:
        event = json.loads(ws.recv(timeout=max(0, deadline - time.monotonic())))
        if event["type"] == "response.output_audio.delta":
            audio.extend(base64.b64decode(event["delta"], validate=True))
        elif event["type"] == "error":
            raise SpeechFailure("Provider refused speech", "provider_error")
        elif event["type"] == "response.done":
            response = event["response"]
            if response["status"] == "incomplete" or len(audio) % 2:
                raise SpeechFailure("Speech incomplete", "cut_stream")
            if response["status"] != "completed":
                raise SpeechFailure("Speech failed", "provider_error")
            if not audio:
                raise SpeechFailure("Speech without audio", "empty_audio")
            transcripts = [part.get("transcript") for item in response.get("output", [])
                           for part in item.get("content", []) if part.get("type") in ("audio", "output_audio")]
            if transcripts and all(isinstance(t, str) and t.strip() for t in transcripts):
                if same_reading(passage, " ".join(transcripts)):
                    return audio
            return None

def worker(fd):
    with socket.socket(fileno=fd) as channel:
        # The verifier exclusively owns the peer. Disconnects, crashes, and
        # session lock close it, including during key resolution / WS handshake.
        def watch_peer():
            try:
                channel.recv(1)
            finally:
                os._exit(0)  # dedicated worker; the OS closes the provider socket

        produced = False
        try:
            with provider_connection() as ws:
                with channel.makefile("rb") as reader:
                    raw = reader.readline(1024 * 1024 + 2)
                if not raw:
                    return
                request = json.loads(raw)
                threading.Thread(target=watch_peer, daemon=True).start()
                for event in render(ws, request["text"]):
                    channel.sendall(line(event))
                    produced = True
            channel.sendall(line({"done": True}))
        except Exception as error:
            reason = (error.reason if isinstance(error, SpeechFailure)
                      else "timed_out" if isinstance(error, TimeoutError) else "worker_failed")
            channel.sendall(line({"error": INTERRUPTED if produced else UNAVAILABLE, "reason": reason}))


def project_root():
    """tm resolves the speech key's project scope from the repository the worker runs in."""
    configured = os.environ.get("TRUSTY_TOOLS_REPO")
    if configured:
        return Path(configured)
    here = Path(__file__).resolve()
    root = next((path for path in here.parents if (path / ".git").exists()), None)
    if root is None:
        raise FileNotFoundError(f"Set TRUSTY_TOOLS_REPO: no repository encloses {here}.")
    return root


def start_worker(channel):
    # Use GUI-independent paths. The project scope and only the speech key
    # are resolved by tm. No text, audio or credential travels in argv.
    return subprocess.Popen([str(TM), "secrets", "exec", "--env", SPEECH_KEY, "--",
                             sys.executable, "-I", str(Path(__file__).resolve()), str(channel.fileno())],
                            cwd=project_root(), pass_fds=(channel.fileno(),), stdin=subprocess.DEVNULL,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def open_worker():
    relay, child = socket.socketpair()
    try:
        with child:
            return relay, start_worker(child)
    except BaseException:
        relay.close()
        raise


class PreparedVoice:
    """One unused, text-free connection per unlocked native session."""
    def __init__(self):
        self.lock = threading.Lock()
        self.slot = None
        self.timer = None

    def prepare(self):
        with self.lock:
            if self.slot is not None:
                return
            self.slot = open_worker()
            self.timer = threading.Timer(30, self.expire, args=(self.slot,))
            self.timer.daemon = True
            self.timer.start()

    def expire(self, expected):
        with self.lock:
            if self.slot is not expected:
                return
            self.slot = None
        relay, worker = expected
        relay.close()
        worker.wait()

    def take(self):
        with self.lock:
            slot = self.slot
            if slot is None:
                return None
            self.slot = None
            self.timer.cancel()
        relay, worker = slot
        # A failed handshake may have already sent an error or closed its end.
        if select.select([relay], [], [], 0)[0] or worker.poll() is not None:
            relay.close()
            threading.Thread(target=worker.wait, daemon=True).start()
            return None
        return slot


class ClientClosed(Exception):
    """The client went away; not a server fault."""


REASONS = ("refused", "timed_out", "provider_error", "empty_audio", "cut_stream", "other")


class WorkerError(OSError):
    """The worker reported an error; `reason` is its log code."""
    def __init__(self, reason):
        super().__init__("Speech worker failed")
        self.reason = reason if reason in REASONS else "worker_failed"


def log_end(reason, status, started=None, characters=0, frames=0, audio_bytes=0, skipped=0):
    """One stderr line for a request that ended without complete audio (#14217): codes and counts only."""
    took = 0 if started is None else round((time.monotonic() - started) * 1000)
    try:
        sys.stderr.write(f"speech ended: reason={reason} status={status or '-'} ms={took} "
                         f"characters={characters} frames={frames} audio_bytes={audio_bytes}"
                         + (f" skipped={skipped}" if skipped else "") + "\n")
        sys.stderr.flush()
    except (AttributeError, OSError, ValueError):
        pass  # no usable stderr; a log failure must not end the request


def response(handler, code, message):
    """Refuse a request before any speech work, and log it."""
    log_end("other", code)
    send_error(handler, code, message)


def send_error(handler, code, message):
    body = line({"error": message})
    handler.send_response(code)
    handler.send_header("Content-Type", "application/json")
    handler.send_header("Cache-Control", "no-store")
    handler.send_header("Content-Length", str(len(body)))
    handler.end_headers()
    handler.wfile.write(body)


def send_frame(handler, frame, first):
    try:
        if first:
            handler.send_response(200)
            handler.send_header("Content-Type", "application/x-ndjson")
            handler.send_header("Cache-Control", "no-store")
            handler.end_headers()
        handler.wfile.write(frame)
        handler.wfile.flush()
    except TimeoutError:
        raise  # the client is still there but stopped reading
    except OSError as error:
        raise ClientClosed from error


def serve(handler, body):
    try:
        value = json.loads(body)
        text = value["text"]
        if not isinstance(text, str) or not text.strip():
            raise ValueError
    except (KeyError, IndexError, TypeError, ValueError, RecursionError):
        return response(handler, 400, "Supply nonempty text to read aloud.")

    started = done = False
    proc = None
    begun = time.monotonic()
    reason, status, frames, audio_bytes, skipped = "other", None, 0, 0, 0
    try:
        prepared = getattr(handler.server, "prepared_voice", None)
        relay, proc = (prepared.take() if prepared else None) or open_worker()
        with relay:
            relay.setblocking(False)
            # Sending in the select loop also permits cancellation before the
            # worker is ready to read a large reply from the local socket.
            pending = memoryview(line({"text": text}))
            buffer = bytearray()
            deadline = time.monotonic() + 45
            handler.connection.settimeout(20)
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError
                readable, writable, _ = select.select([relay, handler.connection], [relay] if pending else [], [], remaining)
                if handler.connection in readable:
                    # EOF (or unexpected pipelined input) ends this speech request.
                    # A revoked session is shut down here too, and that is not the client.
                    try:
                        reason = "client_closed" if handler.may_deliver() else "other"
                    except Exception:  # noqa: BLE001 - #14217: this check only picks the log code
                        reason = "other"
                    return
                if writable:
                    pending = pending[relay.send(pending):]
                if relay not in readable:
                    continue
                packet = relay.recv(65536)
                if not packet:
                    raise OSError("Speech worker closed")
                buffer.extend(packet)
                while (end := buffer.find(b"\n")) >= 0:
                    frame = bytes(buffer[:end + 1])
                    del buffer[:end + 1]
                    event = json.loads(frame)
                    if not handler.may_deliver():
                        return
                    if event.get("error"):
                        raise WorkerError(event.get("reason"))
                    if not started and not event.get("audio") and not event.get("skipped"):
                        raise WorkerError("other")  # the text holds no word to speak
                    first, started = not started, True
                    send_frame(handler, frame, first)
                    status = 200
                    if event.get("done") is True:
                        done, reason = True, "passages_skipped"
                        return
                    if event.get("skipped"):
                        # Only audio extends the deadline, so refusals in a row stay bounded.
                        skipped += event["skipped"]
                        continue
                    frames += 1
                    audio = event.get("audio", "")
                    audio_bytes += len(audio) * 3 // 4 - audio.count("=")
                    deadline = time.monotonic() + 125
                if len(buffer) > 32768:
                    raise ValueError("Oversize worker frame")
    except ClientClosed:
        reason = "client_closed"
    except (OSError, ValueError) as error:
        reason = (error.reason if isinstance(error, WorkerError)
                  else "timed_out" if isinstance(error, TimeoutError) else "worker_failed")
        try:
            if started:
                handler.wfile.write(line({"error": PART_UNSPOKEN if reason == "refused" else INTERRUPTED}))
                handler.wfile.flush()
            else:
                send_error(handler, 503, UNAVAILABLE)
                status = 503
        except OSError:
            pass  # the client already closed its end
    finally:
        if not done or skipped:
            log_end(reason, status, begun, len(text), frames, audio_bytes, skipped)
        if proc is not None:
            # Peer EOF releases the worker (including its live provider socket).
            # Give tm time to close the grant before terminating a stuck launcher.
            try:
                proc.wait(timeout=1)
            except subprocess.TimeoutExpired:
                proc.terminate()
                try:
                    proc.wait(timeout=1)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()


if __name__ == "__main__":
    worker(int(sys.argv[1]))
