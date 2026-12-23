"""Phone sessions for the mobile gateway: open, renew, the sign-in cap and retire (#13125).

Why: the session rules are security policy, and two gateway copies carry them. This file is
the same in assistants-app-native/NativeSession and the prototype mobile-gateway directory,
and test_session_parity.py imports both copies and fails if they differ.
What: `Sessions` holds challenges and sessions in memory; a restart ends every session.
Test: test_mobile_gateway.py (NativeSession), test_session_parity.py (prototype).
"""

import hashlib
import itertools
import re
import secrets
import threading
import time

from gateway import SIGN_IN_CAP, public, sign_in_clocks, verify, within_cap

NONCE = re.compile(r"[0-9a-fA-F-]{36}")
SESSION_LIFETIME = 3600
CHALLENGE_LIFETIME = 60
MAX_CHALLENGES = 128
MAX_SESSIONS = 64
# #13125: at most this many rows per phone; the next open or renew evicts the oldest.
MAX_DEVICE_SESSIONS = 2
# #13125: domain strings keep an open proof and a renew proof apart.
OPEN_DOMAIN = "ta-mobile-session-v1"
RENEW_DOMAIN = "ta-mobile-renew-v1"
SESSION_CONSTANTS = (
    "SIGN_IN_CAP", "SESSION_LIFETIME", "CHALLENGE_LIFETIME", "MAX_CHALLENGES", "MAX_SESSIONS",
    "MAX_DEVICE_SESSIONS", "OPEN_DOMAIN", "RENEW_DOMAIN",
)


class Sessions:
    """All challenges and sessions disappear on service restart; approval survives."""

    def __init__(self, store, clock=sign_in_clocks):
        self.store = store
        self.lock = threading.Lock()
        self.challenges = {}
        self.sessions = {}
        self.clock = clock
        self.serial = itertools.count()

    def prune(self):
        now = time.monotonic()
        for table in (self.challenges, self.sessions):
            for token in [token for token, row in table.items() if row["expires"] <= now]:
                del table[token]

    def issue(self, key):
        grant = self.store.grant(key)
        if not grant:
            return 403, {}
        with self.lock:
            self.prune()
            if len(self.challenges) >= MAX_CHALLENGES:
                return 429, {}
            challenge = secrets.token_hex(32)
            self.challenges[challenge] = dict(key=key, grant=grant, expires=time.monotonic() + CHALLENGE_LIFETIME)
        return 200, {"challenge": challenge}

    def take(self, key, challenge, proof, message):
        """Spend one challenge for `key` against a proof over `message`; None if refused."""
        row = self.challenges.get(challenge)
        if not row or row["key"] != key or row["grant"] != self.store.grant(key):
            return None
        verify(public(key), proof, message)
        del self.challenges[challenge]
        return row

    def open(self, key, challenge, proof):
        """Why: a Face ID or sign-in starts a new lineage; the cap counts from here (#13125).
        What: spends a challenge against an OPEN_DOMAIN proof and stamps `signed_in_at` from the
        gateway's own clocks; nothing the client sends sets it. Older rows of the phone retire.
        A clock failure answers 503 before the challenge is spent, so nothing changes.
        Test: `test_open_stamps_sign_in_server_side`, `test_open_and_renew_proofs_are_not_interchangeable`,
        `test_open_clock_failure_answers_503_and_spends_nothing`.
        """
        with self.lock:
            self.prune()
            try:
                signed_in_at = self.clock()
            except OSError:
                # #13125: no sign-in time, no session; the challenge stays unspent.
                return 503, {}
            row = self.take(key, challenge, proof, "\n".join([OPEN_DOMAIN, challenge, key]))
            if row is None:
                return 403, {}
            handle = self.admit(key, row["grant"], signed_in_at, fresh=True)
            if handle is None:
                return 429, {}
        return 200, {"session": handle, "identity": self.store.enrollment["publicKey"]}

    def renew(self, key, old, challenge, proof):
        """Why: a silent renewal must never extend the sign-in cap (#13125 B-1).
        What: spends a challenge against a RENEW_DOMAIN proof over the old handle, then requires
        the old row to pass `active_for_new` (live, not retired, in cap, grant equal). The new row
        copies `signed_in_at` from the old one; the old row retires. 403 refuses the device or
        proof, 401 an unknown, retired or capped handle.
        Test: `test_renew_at_cap_minus_one_minute_still_dies_at_cap`,
        `test_renew_refused_for_retired_capped_or_revoked_handle`.
        """
        with self.lock:
            self.prune()
            row = self.take(key, challenge, proof, "\n".join([RENEW_DOMAIN, old, challenge, key]))
            if row is None:
                return 403, {}
            prior = self.sessions.get(old)
            if not prior or prior["key"] != key or not self.active_for_new(old):
                return 401, {}
            # #13125: the lineage keeps its sign-in time; renew never resets the cap.
            handle = self.admit(key, row["grant"], prior["signed_in_at"], fresh=False)
        return 200, {"session": handle, "identity": self.store.enrollment["publicKey"]}

    def admit(self, key, grant, signed_in_at, fresh):
        """Why: a re-auth mid-turn must not orphan the stream (#13125 17:36Z), and one phone
        must not hold unbounded rows.
        What: evicts this phone's oldest rows down to MAX_DEVICE_SESSIONS - 1, retires the
        rest (no new requests; their streams run on), then adds the new row. Only a fresh open
        meets the global MAX_SESSIONS refusal, checked before anything changes; a renew never.
        Test: `test_third_session_evicts_oldest_and_renew_is_never_refused`.
        """
        mine = sorted((s["serial"], h) for h, s in self.sessions.items() if s["key"] == key)
        evict = mine[: max(0, len(mine) - (MAX_DEVICE_SESSIONS - 1))]
        if fresh and len(self.sessions) - len(evict) >= MAX_SESSIONS:
            return None
        for _, handle in evict:
            del self.sessions[handle]
        for _, handle in mine[len(evict):]:
            retired = self.sessions[handle]
            retired["retired"] = True
            # #13125: a retired row lives on only for a stream already authorized on it.
            retired["expires"] = max(retired["expires"], time.monotonic() + SESSION_LIFETIME)
        handle = secrets.token_hex(32)
        self.sessions[handle] = dict(
            key=key, grant=grant, expires=time.monotonic() + SESSION_LIFETIME, nonces=set(),
            signed_in_at=signed_in_at, retired=False, serial=next(self.serial),
        )
        return handle

    def in_cap(self, row):
        """True while the row's lineage is inside SIGN_IN_CAP; a clock failure refuses (#13125)."""
        try:
            now = self.clock()
        except OSError:
            return False
        return within_cap(row["signed_in_at"], now, SIGN_IN_CAP)

    def stream_alive(self, handle, workspace=False):
        """Why: a stream already authorized must survive a retire, or a re-auth mid-turn loses
        the reply (#13125 B-2).
        What: live row, inside the cap, grant equal to the store's, and the workspace grant
        when asked. Retire is ignored. `may_deliver` and `service_actions` use it.
        Test: `test_stream_survives_retire_but_dies_at_cap`, `test_revocation_shuts_retired_handle_stream`.
        """
        row = self.sessions.get(handle)
        return bool(
            row
            and row["expires"] > time.monotonic()
            and self.in_cap(row)
            and self.store.grant(row["key"]) == row["grant"]
            and (not workspace or self.store.workspace_allowed(row["key"], row["grant"]))
        )

    def active_for_new(self, handle, workspace=False):
        """Why: a retired handle must take no new request, kept-alive connection or not (#13125 B-2).
        What: `stream_alive` and not retired. Every new request and every renew uses it.
        Test: `test_kept_alive_connection_reusing_retired_handle_gets_401`.
        """
        return self.stream_alive(handle, workspace) and not self.sessions[handle]["retired"]

    def authorize(self, handle, nonce, method, path, body, proof):
        with self.lock:
            if not NONCE.fullmatch(nonce) or not self.active_for_new(handle):
                return 401
            row = self.sessions[handle]
            verify(
                public(row["key"]),
                proof,
                "\n".join(["ta-request-v1", handle, nonce, method, path, hashlib.sha256(body).hexdigest()]),
            )
            if nonce in row["nonces"]:
                return 409
            if len(row["nonces"]) >= 32768:
                del self.sessions[handle]
                return 401
            row["nonces"].add(nonce)
            return 200
