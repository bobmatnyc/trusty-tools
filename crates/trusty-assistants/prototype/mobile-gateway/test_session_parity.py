"""Fail when the two mobile-gateway copies disagree on session rules (#13125 B-4).

Why: assistants-app-native/NativeSession is the source of truth and this prototype keeps a
second copy; a change to one alone would leave the other on the old cap and renew rules.
What: imports both copies side by side (no text diff) and compares the session constants,
the compiled cap/renew/retire code, the gateway routes that call it, and one scripted
open/renew/cap/evict run against each copy.
Test: from this directory, run bare discovery: `python3 -I -m unittest -v`. A named module
(`python3 -I -m unittest test_session_parity`) fails to import, because -I leaves the
current directory off sys.path.
"""

import base64
import hashlib
import http.client
import importlib
import sys
import threading
import types
import unittest
import uuid
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec

HERE = Path(__file__).resolve().parent
NATIVE = HERE.parents[3] / "assistants-app-native" / "NativeSession"
# #14837: marin_usage is imported by marin_speech, so each copy loads its own.
SHARED = ("gateway", "marin_speech", "marin_usage", "speech_pauses", "spoken_numbers", "mobile_sessions",
          "mobile_gateway", "access_log")
CAP_NAMES = ("SIGN_IN_CAP", "SLEEP_CLOCK")


def load(folder):
    """Import gateway, mobile_sessions and mobile_gateway from `folder` under private names."""
    saved_path, saved = list(sys.path), {n: sys.modules.pop(n) for n in SHARED if n in sys.modules}
    sys.path.insert(0, str(folder))
    try:
        return types.SimpleNamespace(**{n: importlib.import_module(n)
                                        for n in ("gateway", "mobile_sessions", "mobile_gateway")})
    finally:
        sys.path[:] = saved_path
        for name in SHARED:
            sys.modules.pop(name, None)
        sys.modules.update(saved)


def shape(code):
    """A code object's behaviour-bearing parts, without file name or line numbers."""
    consts = tuple(shape(c) if isinstance(c, types.CodeType) else c for c in code.co_consts)
    return code.co_code, consts, code.co_names, code.co_varnames, code.co_flags


def session_code(copy):
    """Every compiled function that carries the cap, renew and retire rules."""
    found = {"sign_in_clocks": copy.gateway.sign_in_clocks, "within_cap": copy.gateway.within_cap}
    found.update({name: fn for name, fn in vars(copy.mobile_sessions.Sessions).items() if callable(fn)})
    return {name: shape(fn.__code__) for name, fn in found.items()}


class FakeStore:
    """Test-only device store: one enrolled phone whose grant the test can revoke."""

    def __init__(self, key):
        self.key, self.live = key, "grant"
        self.enrollment = {"publicKey": key}

    def grant(self, key):
        return self.live if key == self.key else None

    def workspace_allowed(self, key, grant):
        return False


def scripted_run(copy):
    """Open, renew near the cap, trip the cap, evict past two rows, revoke; return outcomes."""
    phone = ec.generate_private_key(ec.SECP256R1())
    raw = phone.public_key().public_bytes(serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)
    key = base64.b64encode(raw).decode()
    clock = [1_800_000_000.0, 1000.0]
    store = FakeStore(key)
    sessions = copy.mobile_sessions.Sessions(store, clock=lambda: tuple(clock))
    ms = copy.mobile_sessions

    def sign(*fields):
        return base64.b64encode(phone.sign("\n".join(fields).encode(), ec.ECDSA(hashes.SHA256()))).decode()

    def challenge():
        return sessions.issue(key)[1]["challenge"]

    def renew(old):
        c = challenge()
        code, data = sessions.renew(key, old, c, sign(ms.RENEW_DOMAIN, old, c, key))
        return code, data.get("session")

    c = challenge()
    first = sessions.open(key, c, sign(ms.OPEN_DOMAIN, c, key))[1]["session"]
    clock[0] += ms.SIGN_IN_CAP - 60
    clock[1] += ms.SIGN_IN_CAP - 60
    code, second = renew(first)
    out = [code, sessions.active_for_new(first), sessions.stream_alive(first), sessions.active_for_new(second)]
    code, third = renew(second)
    out += [code, sorted(sessions.sessions) == sorted([second, third])]
    clock[1] += 60
    out += [sessions.active_for_new(third), sessions.stream_alive(second), renew(third)[0]]
    c = challenge()
    fresh = sessions.open(key, c, sign(ms.OPEN_DOMAIN, c, key))[1]["session"]
    out += [sessions.active_for_new(fresh), first in sessions.sessions]
    store.live = "revoked"
    out += [sessions.active_for_new(fresh), sessions.stream_alive(fresh)]
    return out


def forwarded(copy, method, path, body, upstream_reply):
    """One request through ``copy``'s signed gateway to a stub upstream; (body sent on, reply bytes)."""
    seen = []

    class Upstream(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def answer(self):
            seen.append(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(upstream_reply)

        do_GET = do_POST = answer

    key = ec.generate_private_key(ec.SECP256R1())
    upstream = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)

    class Local(copy.gateway.Gateway):
        upstream_port = upstream.server_port

    front = ThreadingHTTPServer(("127.0.0.1", 0), Local)
    front.key, front.challenge = key.public_key(), str(uuid.uuid4())
    front.used, front.nonce_lock = set(), threading.Lock()
    for server in (upstream, front):
        threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        nonce = str(uuid.uuid4())
        text = "\n".join(["ta-request-v1", front.challenge, nonce, method, path, hashlib.sha256(body).hexdigest()])
        signature = base64.b64encode(key.sign(text.encode(), ec.ECDSA(hashes.SHA256()))).decode()
        with closing(http.client.HTTPConnection(*front.server_address, timeout=4)) as conn:
            conn.request(method, path, body=body or None,
                         headers={"X-TA-Nonce": nonce, "X-TA-Signature": signature})
            reply = conn.getresponse().read()
    finally:
        for server in (front, upstream):
            server.shutdown()
            server.server_close()
    return seen[0], reply


class SessionParity(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.native, cls.prototype = load(NATIVE), load(HERE)

    def test_both_copies_load_from_their_own_folders(self):
        for copy, folder in ((self.native, NATIVE), (self.prototype, HERE)):
            for module in vars(copy).values():
                self.assertEqual(Path(module.__file__).resolve().parent, folder.resolve())

    def test_session_constants_match(self):
        names = self.native.mobile_sessions.SESSION_CONSTANTS
        self.assertEqual(names, self.prototype.mobile_sessions.SESSION_CONSTANTS)
        for name in names:
            with self.subTest(name=name):
                self.assertEqual(getattr(self.native.mobile_sessions, name),
                                 getattr(self.prototype.mobile_sessions, name))
        for name in CAP_NAMES:
            with self.subTest(name=name):
                self.assertEqual(getattr(self.native.gateway, name), getattr(self.prototype.gateway, name))
        self.assertEqual(self.native.gateway.SIGN_IN_CAP, 12 * 60 * 60)

    def test_cap_and_renew_code_match(self):
        native, prototype = session_code(self.native), session_code(self.prototype)
        self.assertEqual(sorted(native), sorted(prototype))
        for name in native:
            with self.subTest(function=name):
                self.assertEqual(native[name], prototype[name])

    def test_both_gateways_route_through_the_split_checks(self):
        for copy in (self.native, self.prototype):
            gateway, server = copy.mobile_gateway.MobileGateway, copy.mobile_gateway.MobileServer
            self.assertIs(copy.mobile_gateway.Sessions, copy.mobile_sessions.Sessions)
            self.assertIn("stream_alive", gateway.may_deliver.__code__.co_names)
            self.assertIn("stream_alive", server.service_actions.__code__.co_names)
            self.assertIn("renew", gateway.mobile.__code__.co_names)
            for fn in (gateway.may_deliver, server.service_actions, gateway.mobile):
                self.assertNotIn("active", fn.__code__.co_names)

    def test_scripted_session_run_matches(self):
        expected = [200, False, True, True, 200, True, False, False, 401, True, False, False, False]
        self.assertEqual(scripted_run(self.native), expected)
        self.assertEqual(scripted_run(self.prototype), expected)

    def test_both_copies_pass_a_spoken_body_and_features_unchanged(self):
        """#14811: each copy forwards the marker and the features list byte for byte."""
        body = b'{"text": "yes",  "spoken": true}'
        listed = b'{"assistants":[{"id":"izzie","features":["spoken_turn_v1","later"]}]}'
        for copy in (self.native, self.prototype):
            with self.subTest(copy=copy.gateway.__file__):
                self.assertEqual(forwarded(copy, "POST", "/api/assistants/izzie/chat/turn", body, b"{}")[0], body)
                self.assertEqual(forwarded(copy, "GET", "/api/assistants", b"", listed)[1], listed)

    def test_speech_comparison_matches(self):
        native, prototype = self.native.gateway.marin_speech, self.prototype.gateway.marin_speech
        for name in ("UNITS", "TENS", "ORDINALS", "MONEY", "OUTSIDE", "AMOUNT", "PLAIN", "ORDINAL", "CLOCK"):
            with self.subTest(name=name):
                self.assertEqual(getattr(native, name), getattr(prototype, name))
        for name in ("spoken_words", "cardinals", "simple_pieces", "spoken_number", "with_unit",
                     "simple_form", "same_speech", "render_passage"):
            with self.subTest(function=name):
                self.assertEqual(shape(getattr(native, name).__code__), shape(getattr(prototype, name).__code__))
        self.assertEqual(native.number_phrases(), prototype.number_phrases())
        self.assertTrue(prototype.same_speech("It costs $5.", "it costs five dollars"))
        self.assertFalse(prototype.same_speech("It costs $5.", "it costs fifty dollars"))

    def test_speech_relay_matches(self):
        """Only the repository lookup of the worker may differ (#14217)."""
        native, prototype = self.native.gateway.marin_speech, self.prototype.gateway.marin_speech
        for name in ("AFTERNOON", "REASONS", "UNAVAILABLE", "INTERRUPTED", "PART_UNSPOKEN",
                     "BAD_CONTROLS", "INSTRUCTIONS", "TONES", "PAUSES", "PACE", "SPEED_FIELD", "ABBREVIATIONS"):
            with self.subTest(name=name):
                self.assertEqual(getattr(native, name), getattr(prototype, name))
        for name in ("passages", "speech_passages", "ungrouped", "certain_form", "same_reading", "render",
                     "worker", "log_end", "send_frame", "serve", "response", "without_quotes", "pause_parts",
                     "controlled_passages", "checked_controls", "audio_frames", "set_pace",
                     "send_controls", "send_json", "send_error"):
            with self.subTest(function=name):
                self.assertEqual(shape(getattr(native, name).__code__), shape(getattr(prototype, name).__code__))

    def test_speech_pauses_are_the_same_file(self):
        self.assertEqual((NATIVE / "speech_pauses.py").read_bytes(), (HERE / "speech_pauses.py").read_bytes())

    def test_marin_usage_is_the_same_file(self):
        """#14837: the speech relay of both copies counts use with this module."""
        self.assertEqual((NATIVE / "marin_usage.py").read_bytes(), (HERE / "marin_usage.py").read_bytes())


if __name__ == "__main__":
    unittest.main()
