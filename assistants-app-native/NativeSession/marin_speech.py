"""Signed gateway speech relay and its short-lived, credential-scoped synthesis worker."""
import base64
from contextlib import contextmanager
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

sys.dont_write_bytecode = True  # the worker runs inside the signed Mac app
sys.path.append(str(Path(__file__).resolve().parent))  # the worker runs this file with -I
from spoken_numbers import (AMOUNT, CLOCK, MONEY, ORDINAL, ORDINALS, OUTSIDE, PLAIN, TENS, UNITS,  # noqa: E402, F401
                            cardinals, number_phrases, simple_pieces, spoken_number, with_unit)

MODEL = "gpt-realtime-2.1-mini"
TM = Path.home() / ".cargo/bin/tm"
SPEECH_KEY = "OPENAI_API_KEY=OPENAI.OPENAI-TRUSTY-ASSISTANTS-SPEECH"
UNAVAILABLE = "Marin is unavailable. Try again shortly."
INTERRUPTED = "Marin’s audio stream was interrupted. Try reading the reply again."
PART_UNSPOKEN = "Marin left out part of this reply. Read it in the chat."
BAD_CONTROLS = "Unknown or invalid voice setting."
INSTRUCTIONS = "Speak exactly the supplied text, from its first word to its last."
# The voice controls of a speech request. The app sends a name; the sentence for it is fixed here.
TONES = {
    "today": "",
    "warm": " Use a warm and friendly voice.",
    "calm": " Use a calm and quiet voice.",
    "cheerful": " Use a bright and cheerful voice.",
    "serious": " Use a serious and factual voice.",
}
PACE = (0.8, 1.2)  # in steps of 0.05; 1.0 is today's speech
# From the provider's reference, see the app contract "Marin controls", provider facts. The reference does not name
# MODEL for this field; a check with the real provider must confirm it.
SPEED_FIELD = ("session", "audio", "output", "speed")
PAUSES = (0, 250, 500, 750, 1000)  # milliseconds of silence between sentences
# Common abbreviations of four or more letters: the "." after them may not end a sentence.
ABBREVIATIONS = frozenset("""
    appt approx ariz asst assn assoc atty benj bldg blvd brig bros calif capt cert chap chas cmdr colo comdr conn
    corp dept dist elec engr esqs estd excl figs gens geog govt hosp incl inst intl lieut mass messrs mich minn misc
    miss natl nebr okla penn pres prof profs prov regt reps resp robt secs secy sens sept supp supt temp tenn thos
    thur thurs treas tues univ vols wash weds""".split())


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


AFTERNOON = re.compile(r"\b((?:at|until|from|before|after|since) )(1[3-9]|2[0-3])(:[0-5][0-9])"
                       r"(?![\w:]|[-–.,][0-9]| ?[ap]\.?m\b| in\b)", re.IGNORECASE)
# A capital word after "Dr." that is no name: a street direction or the start of the next sentence.
NO_NAME = "North|South|East|West|A|An|And|But|He|I|If|In|It|On|She|So|That|The|Then|There|They|This|We|When|You"
DOCTOR = re.compile(r"(^|[,;:.!?] |(?<!\w)(?!(?:the|a|this|that) )[a-z]+ )Dr\.(?= (?!(?:" + NO_NAME + r")\b)[A-Z])")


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
# What: writes out the few forms with one certain reading: "Dr." before a name but not after one ("Elm Dr."), and
# 13:00 to 23:59 after a word that makes it a time (not "16:10" as a ratio).
# Test: `test_certain_readings`, `test_uncertain_readings_are_refused`
def certain_form(passage):
    return AFTERNOON.sub(lambda time: f"{time[1]}{int(time[2]) - 12}{time[3]} pm", DOCTOR.sub(r"\1Doctor", passage))


# Whether the transcript speaks `passage`, as written or in its certain form. A certain form with a digit is
# compared by `simple_form` only: `spoken_words` drops "$", "%", "-" and ".".
def same_reading(passage, transcript):
    certain = certain_form(passage)
    if same_speech(passage, transcript) or not re.search(r"\d", certain) and same_speech(certain, transcript):
        return True
    try:
        return simple_form(ungrouped(certain)) == simple_form(ungrouped(transcript))
    except Exception:
        return False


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


def without_quotes(text):
    """`text` with each quote overwritten by "#", at the same length; "" if the quote marks do not pair."""
    pieces, end, start = [], 0, None
    for mark in re.finditer('["“”„«»]', text):
        before, after = text[max(mark.start() - 1, 0):mark.start()], text[mark.end():mark.end() + 1]
        opens = mark[0] in "“„«" or mark[0] == '"' and (not before.strip() or before in "([—–-") and bool(after.strip())
        closes = mark[0] in "”»" or mark[0] == '"' and bool(before.strip()) and not after.isalnum()
        if opens == closes or opens != (start is None):
            return ""
        if opens:
            start = mark.start()
        else:
            pieces += [text[end:start], "#" * (mark.end() - start)]
            end, start = mark.end(), None
    # A single mark may be an apostrophe, so everything from the first opening one to the last closing one counts.
    return "" if start is not None else re.sub(
        r"(?<!\w)['‘’](?=\S)(?:.*['’](?!\w)|.*)", lambda quote: "#" * len(quote[0]),
        "".join(pieces) + text[end:], count=1, flags=re.DOTALL)


# Why: silence inside a number, a name or a quote would change how the reply is understood.
# What: cuts `text` after a paragraph, and after "." or "?" behind a word of four letters that is no listed
# abbreviation, before a capital letter. In doubt there is no cut. "!" is no place: it can belong to a name.
# Test: `test_safe_places`, `test_no_pause_in_doubt`, `test_every_word_is_kept_in_order`
def pause_parts(text):
    parts, start = [], 0
    for place in re.finditer(r"\n\s*\n|(?<![\w.@/\\])([^\W\d_]{4,})[.?]\s+(?=(\S))", without_quotes(text)):
        paragraph = place[1] is None or re.search(r"\n\s*\n", place[0])
        if not paragraph and (place[1].casefold() in ABBREVIATIONS or not place[2].isupper()):
            continue
        parts.append(text[start:place.end()].strip())
        start = place.end()
    return [part for part in [*parts, text[start:].strip()] if part]


def controlled_passages(text, pause):
    """Each passage, and whether a pause belongs before it."""
    for number, part in enumerate(pause_parts(text) if pause else [text]):
        for index, passage in enumerate(passages(part, limit=240) if number else speech_passages(part)):
            yield number > 0 and index == 0, passage


# The controls that differ from today's speech, or ValueError.
def checked_controls(value):
    if not isinstance(value, dict) or value.keys() - {"pace", "pause_ms", "tone"}:
        raise ValueError("Unknown control")
    pause, tone = value.get("pause_ms", 0), value.get("tone", "today")
    if type(pause) is not int or pause not in PAUSES or not isinstance(tone, str) or tone not in TONES:
        raise ValueError("Invalid control")
    pace = value.get("pace", 1)
    # The first test also stops NaN and infinity; the tolerance is for the float noise of a slider.
    if type(pace) not in (int, float) or not 0 < pace < 2 or abs(pace * 20 - round(pace * 20)) > 1e-6:
        raise ValueError("Invalid pace")
    pace = round(pace * 20) / 20
    if not PACE[0] <= pace <= PACE[1]:
        raise ValueError("Invalid pace")
    return ({"pace": pace} if pace != 1 else {}) | ({"pause_ms": pause} if pause else {}) | ({"tone": tone} if tone != "today" else {})


# Why: speech at another pace than the chosen one must not pass in silence.
# What: sets the session's speed and waits until the provider confirms that value; anything else is `pace_refused`.
# Test: `test_pace_is_set_once_before_the_first_passage`, `test_an_unconfirmed_pace_is_never_spoken`
def set_pace(ws, pace):
    update = pace
    for name in reversed(SPEED_FIELD):
        update = {name: update}
    update["session"]["type"] = "realtime"
    ws.send(json.dumps({"type": "session.update", **update}))
    event, deadline = {}, time.monotonic() + 10
    while event.get("type") not in ("session.updated", "error"):
        event = json.loads(ws.recv(timeout=max(0, deadline - time.monotonic())))
    for name in SPEED_FIELD:
        event = event.get(name) if isinstance(event, dict) else None
    if type(event) not in (int, float) or abs(event - pace) > 1e-6:
        raise SpeechFailure("The provider did not set the pace", "pace_refused")


def audio_frames(audio):
    for start in range(0, len(audio), 8192):
        yield {"audio": base64.b64encode(audio[start:start + 8192]).decode("ascii")}


# Why: one refused passage ended the whole request after its first clause (#14217).
# What: yields audio frames in order, and {"skipped": n} where n refused passages are left out. A passage gets one
# more try first. Nothing is yielded before there is audio. If any passage was left out, `SpeechRefused` is raised
# after the last one: a gap is never reported as success, because the apps show only errors.
# `controls` come from `checked_controls`. A pause is silence just before the next audio. The second try leaves the
# tone out, so a tone loses no more passages than today.
# Test: `test_refused_passage_does_not_end_the_request`, `test_refused_first_passage_is_never_a_success`,
# `test_messages_and_stream_are_the_recorded_ones`, `test_second_try_uses_todays_instructions`
def render(ws, text, controls=None):
    controls = controls or {}
    pause, instructions = controls.get("pause_ms", 0), INSTRUCTIONS + TONES[controls.get("tone", "today")]
    if "pace" in controls:
        set_pace(ws, controls["pace"])
    produced, skipped, paused = False, 0, False
    for new_part, passage in controlled_passages(text, pause):
        paused = paused or new_part
        if not spoken_words(passage):
            continue
        audio = render_passage(ws, passage, instructions) or render_passage(ws, passage, INSTRUCTIONS)
        if audio is None:
            skipped += 1
            if produced:
                yield {"skipped": 1}
            continue
        if skipped and not produced:
            yield {"skipped": skipped}
        if paused and produced:
            yield from audio_frames(bytes(pause * 48))  # 24 kHz, 16 bit
        produced, paused = True, False
        yield from audio_frames(audio)
    if skipped:
        raise SpeechRefused("Speech did not match the reply")


def render_passage(ws, passage, instructions=INSTRUCTIONS):
    ws.send(json.dumps({"type": "response.create", "response": {
        "conversation": "none", "output_modalities": ["audio"], "max_output_tokens": 4096,
        "audio": {"output": {"voice": "marin", "format": {"type": "audio/pcm", "rate": 24000}}},
        "instructions": instructions,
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
                for event in render(ws, request["text"], request.get("controls")):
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


REASONS = ("refused", "timed_out", "provider_error", "empty_audio", "cut_stream", "pace_refused", "other")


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


def response(handler, code, message, reason="other", characters=0):
    """Refuse a request before any speech work, and log it."""
    log_end(reason, code, characters=characters)
    send_error(handler, code, message)


def send_error(handler, code, message):
    send_json(handler, code, {"error": message})


# What the app asks before it offers the controls; an older service answers 404.
def send_controls(handler):
    send_json(handler, 200, {"pace": PACE, "pause_ms": [PAUSES[0], PAUSES[-1]], "tone": list(TONES)})


def send_json(handler, code, value):
    body = line(value)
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
    request = {"text": text}
    if "controls" in value:
        try:
            controls = checked_controls(value["controls"])
        except ValueError:
            return response(handler, 400, BAD_CONTROLS, "bad_controls", len(text))
        if controls:
            request["controls"] = controls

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
            pending = memoryview(line(request))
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
                    if event.get("done") and skipped:
                        raise WorkerError("refused")  # a gap is not a success
                    first, started = not started, True
                    send_frame(handler, frame, first)
                    status = 200
                    if event.get("done") is True:
                        done = True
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
        if not done:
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
