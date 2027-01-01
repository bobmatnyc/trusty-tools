"""Live check of page_capture_network in the owner's signed-in Chrome (#13580). Not run in CI.

Why: the fake-Chrome tests (tests/js/netcapture.test.mjs) and the broker tests cannot show what Chrome's real
network events carry for a signed-in page, nor that the shipped extension and broker strip it before the write.
What: drives `trusty-browser-mcp` over stdio as an agent would: `browser_connect`, `browser_select` on the tab
named by TB_LIVE_TAB (which yields the lease), then one `page_capture_network` into a fresh private directory,
then `browser_release`. It asserts on the file without printing any of its contents: mode 0600, entries > 0,
non-zero redaction counts, and that no secret survives anywhere in it (`find_leaks`, which mirrors the DOC-97 4.8.1
rules; IDs, dates and numbers in URLs are kept by design). A failed assertion names the check, never the offending
text. The offline self-tests of `find_leaks` run without TB_LIVE_TAB.
Run (needs the signed-in profile and an open tab on the page to capture):
  TB_LIVE_TAB=<tab id> [TB_LIVE_PROFILE=<profile>] [TB_LIVE_URL_FILTER=/api/] [TB_MCP=<path>] \
    python3 -m pytest -q crates/trusty-browser/tests/extension/test_netcapture_live.py
Without TB_LIVE_TAB the live test is skipped.
Test: `test_a_live_capture_is_private_redacted_and_summary_only`, `test_a_correct_capture_passes_the_leak_check`,
`test_a_surviving_secret_is_found`.
"""

import json
import os
import re
import shutil
import stat
import subprocess
import tempfile
from pathlib import Path
from urllib.parse import unquote_plus

import pytest

TAB = os.environ.get("TB_LIVE_TAB")
needs_tab = pytest.mark.skipif(not TAB, reason="live check: set TB_LIVE_TAB to a tab id in the signed-in profile")

MCP = os.environ.get("TB_MCP") or shutil.which("trusty-browser-mcp") or "trusty-browser-mcp"
SUMMARY_KEYS = ["ok", "path", "entries", "bytes", "truncated", "redactions"]
MASK = "[REDACTED]"
# Name rules of src/pages_netcap_names.rs (DOC-97 4.8.1): strong parts match anywhere in the normalised name.
PARTS = ("token secret passw passphrase auth session sessid connectsid csrf xsrf cookie apikey credential privatekey "
         "jwt signature ticket saml relaystate bearer totp hmac pswd pword codeverifier assertion securitycode verificationvalue").split()
SHORT = "pw pin sid otp psk tkn pass pwd sess mfa sig sso refresh cvc cvc2 cvv cvv2 csc".split()
WEAK = ["key", "code", "access"]
WHOLE = ["pan", "primaryaccountnumber"]
CARD = ("card", "cards", "cc", "creditcard", "debitcard", "bankcard", "paymentcard")
CARD_FIELDS = ("number no num pan cvc cvc2 cvv cvv2 csc validthru exp expdate expmonth expyear expmm expyy expire "
               "expiredate expires expiry expirydate expirymonth expiryyear expiration expirationdate expirationmonth "
               "expirationyear").split()
CARD_HOLDS = ["", "s", "detail", "details", "info", "data"]
CARD_CODES = "cvc cvc2 cvv cvv2 csc securitycode verificationvalue".split()
HEADER_DENIED = {"authorization", "proxy-authorization", "cookie", "set-cookie", "x-api-key", "sec-websocket-protocol"}
URL_HEADERS = {"referer", "location", "content-location", "origin", ":path"}
JWT = re.compile(r"eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}")
CRED = re.compile(r"\b(?:Bearer|Basic) (?!\[REDACTED\])[^\s\"',;}\]]{2,}", re.IGNORECASE)
# Known key prefixes; the lengths keep prose such as "task-list" out.
PREFIXED = re.compile(r"ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}|sk-[A-Za-z0-9_-]{20,}|xox[a-z]-[A-Za-z0-9-]{10,}")
URL_IN_TEXT = re.compile(r"(?:https?|wss?)://[^\s\"'<>`\\]+", re.IGNORECASE)


def normalize(name):
    return re.sub(r"[^A-Za-z0-9]", "", name).lower()


def segments(name):
    out, cur, prev_lower = [], "", False
    for ch in name:
        if not (ch.isascii() and ch.isalnum()):
            if cur:
                out.append(cur)
            cur, prev_lower = "", False
            continue
        if ch.isupper() and prev_lower and cur:
            out.append(cur)
            cur = ""
        prev_lower = ch.islower() or ch.isdigit()
        cur += ch.lower()
    return out + [cur] if cur else out


def short_match(name, norm, names):
    segs = segments(name)
    return norm in names or (bool(segs) and (segs[0] in names or segs[-1] in names))


def card_tail(name, names):
    """The last segments (at most 3, digits-only ones left out) join to a CARD word followed by one of `names` (#14496)."""
    segs = [s for s in segments(name) if not s.isdigit()][-3:]
    tails = ["".join(segs[i:]) for i in range(len(segs))]
    return any(t.startswith(c) and t[len(c):] in names for t in tails for c in CARD)


def name_class(name, card=False):
    """'strong', 'weak' or None, as `pages_netcap_names::class_in`; `card`: directly in a card object."""
    norm = normalize(name)
    if not norm:
        return None
    if any(p in norm for p in PARTS) or short_match(name, norm, SHORT) or norm in WHOLE or \
            card_tail(name, CARD_FIELDS) or (card and norm in CARD_FIELDS):
        return "strong"
    return "weak" if short_match(name, norm, WEAK) else None


def plain(value):
    return 1 <= len(value) <= 15 and re.fullmatch(r"[A-Za-z0-9_.-]+", value) is not None and \
        re.search(r"[A-Za-z]", value) is not None


def masks_text(name, value):
    cls = name_class(name)
    return cls == "strong" or (cls == "weak" and not plain(value))


def header_denied(name):
    segs = segments(name)
    return name.lower() in HEADER_DENIED or name_class(name) == "strong" or (bool(segs) and segs[-1] == "key")


def tokenish(text):
    """A whole JWT, or 32+ base64url characters mixing upper, lower and a digit (R6)."""
    if re.fullmatch(r"eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}(?:\.[A-Za-z0-9_-]*)?", text):
        return True
    return (len(text) >= 32 and re.fullmatch(r"[A-Za-z0-9_-]+", text) is not None
            and re.search(r"\d", text) is not None and re.search(r"[A-Z]", text) is not None
            and re.search(r"[a-z]", text) is not None)


def _pair_leaks(pair):
    name, eq, value = pair.partition("=")
    name, value = unquote_plus(name), unquote_plus(value)
    if not eq:
        return tokenish(name)
    return bool(value) and value != MASK and (masks_text(name, value) or tokenish(value) or bool(JWT.search(value)))


def url_leaks(url):
    """Check names of what a URL still carries: user info, fragment, secret query/path params, token segments."""
    found = set()
    if "#" in url:
        found.add("a fragment survived")
    base, _, query = url.partition("#")[0].partition("?")
    rest = base.partition("://")[2] if "://" in base else None
    if rest is not None:
        authority, slash, path = rest.partition("/")
        if "@" in authority:
            found.add("URL user info survived")
        path = slash + path
    else:
        path = base
    for seg in path.split("/"):
        first, *params = seg.split(";")
        if first != MASK and tokenish(unquote_plus(first)):
            found.add("a token-shaped path segment survived")
        if any(_pair_leaks(q) for q in params):
            found.add("a path parameter secret survived")
    if query and any(_pair_leaks(q) for q in query.split("&") if q):
        found.add("a secret query value survived")
    return found


def text_leaks(text):
    found = set()
    if JWT.search(text):
        found.add("a JWT survived")
    if CRED.search(text):
        found.add("a Bearer/Basic credential survived")
    if PREFIXED.search(text):
        found.add("a known-prefix key survived")
    for m in URL_IN_TEXT.finditer(text):
        found |= url_leaks(m.group(0))
    return found


def _walk(node, secret, found, headers=False, card=False):
    """`secret`: this value sits under a secret name, so anything but the mask is a leak; `card`: in a card object."""
    if isinstance(node, dict):
        card = card or any(normalize(key) in CARD_CODES for key in node)
        for key, val in node.items():
            if headers:
                hit = header_denied(key)
            elif name_class(key, card) == "strong":
                hit = True
            else:  # a weak name masks only a non-plain string; a number or container under it is kept
                hit = isinstance(val, str) and masks_text(key, val)
            denied = secret or hit
            if headers and key.lower() in URL_HEADERS and isinstance(val, str):
                found |= url_leaks(val)
            _walk(val, denied, found, card=card_tail(key, CARD_HOLDS))
    elif isinstance(node, list):
        secret_second = len(node) == 2 and isinstance(node[0], str) and masks_text(node[0], str(node[1]))
        for i, val in enumerate(node):
            _walk(val, secret or (secret_second and i == 1), found, card=card)
    elif isinstance(node, str):
        if secret and node != MASK:
            found.add("a secret-named value survived")
        found |= text_leaks(node)
    elif isinstance(node, (int, float)) and not isinstance(node, bool) and secret:
        found.add("a secret-named value survived")


def find_leaks(text):
    """Names (never values) of the secret kinds still in a capture file's text. Mirrors DOC-97 4.8.1."""
    found = set()
    for line in text.splitlines():
        entry = json.loads(line)
        if isinstance(entry.get("url"), str):
            found |= url_leaks(entry["url"])
        for side in ("request_headers", "response_headers"):
            if isinstance(entry.get(side), dict):
                _walk(entry[side], False, found, headers=True)
        for key, val in entry.items():
            if key not in ("request_headers", "response_headers"):
                _walk(val, False, found)
    return sorted(found)


class Mcp:
    """One `trusty-browser-mcp` process spoken to as JSON-RPC lines on stdio."""

    def __init__(self):
        self.proc = subprocess.Popen(
            [MCP], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True
        )
        self.next = 0
        self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                "clientInfo": {"name": "netcapture-live", "version": "0"}})
        self.notify("notifications/initialized")

    def notify(self, method):
        self.proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": method}) + "\n")
        self.proc.stdin.flush()

    def rpc(self, method, params):
        self.next += 1
        self.proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.next, "method": method,
                                          "params": params}) + "\n")
        self.proc.stdin.flush()
        return json.loads(self.proc.stdout.readline())

    def tool(self, name, arguments):
        result = self.rpc("tools/call", {"name": name, "arguments": arguments})["result"]
        # Only the error flag is reported: an error text never carries capture content, but the check stays terse.
        assert result.get("isError") is False, f"{name} failed"
        return result["structuredContent"]

    def close(self):
        self.proc.stdin.close()
        self.proc.wait(timeout=10)


@needs_tab
def test_a_live_capture_is_private_redacted_and_summary_only():
    out_dir = Path(tempfile.mkdtemp(prefix="tb-netcap-"))
    os.chmod(out_dir, 0o700)
    out = out_dir / "live.jsonl"
    mcp = Mcp()
    try:
        connect = {"profile": os.environ["TB_LIVE_PROFILE"]} if os.environ.get("TB_LIVE_PROFILE") else {}
        mcp.tool("browser_connect", connect)
        lease = mcp.tool("browser_select", {"tab": int(TAB)})["lease"]
        args = {"lease": lease, "window_ms": 15000, "until": "idle", "out_path": str(out), "reload": True}
        if os.environ.get("TB_LIVE_URL_FILTER"):
            args.update(include_bodies=True, url_filter=os.environ["TB_LIVE_URL_FILTER"])
        summary = mcp.tool("page_capture_network", args)
        mcp.tool("browser_release", {"lease": lease})
    finally:
        mcp.close()
    try:
        assert list(summary) == SUMMARY_KEYS, "the result carries more than the summary"
        assert summary["path"] == str(out), "the file is not at out_path"
        mode = stat.S_IMODE(out.stat().st_mode)
        assert mode == 0o600, f"file mode {oct(mode)}"
        assert summary["entries"] > 0, "nothing was captured"
        counts = summary["redactions"]
        assert counts["headers"] > 0, "no header was redacted"
        text = out.read_text()
        assert len(text.splitlines()) == summary["entries"], "entry count differs from the file"
        leaks = find_leaks(text)
        assert not leaks, f"a secret survived: {leaks}"
        for line in text.splitlines():
            assert "#" not in json.loads(line)["url"], "a fragment survived"
    finally:
        shutil.rmtree(out_dir, ignore_errors=True)


def _jsonl(url, request_headers=None, body=None):
    entry = {"url": url, "request_headers": request_headers or {}, "response_headers": {}, "response_body": body}
    return json.dumps(entry) + "\n"


def test_a_correct_capture_passes_the_leak_check():
    uuid = "123e4567-e89b-12d3-a456-426614174000"
    url = f"https://hotel.example/api/rooms/{uuid}?id=8841&checkin=2026-12-24&page=3&token={MASK}"
    capture = _jsonl(url, {"authorization": MASK, "accept": "application/json"},
                     {"price": 129.5, "currency": "USD", "key": "public", "password": MASK})
    assert find_leaks(capture) == []


def test_the_shared_name_table_gives_the_listed_answers():
    """#14496: the leak check reads names as the two passes do."""
    table = json.loads((Path(__file__).parent.parent / "fixtures/capture_names.json").read_text())
    for name, parent, cls in table["names"]:
        body = {name: 12} if parent is None else {parent: {name: 12}}
        assert bool(find_leaks(_jsonl("https://x.example/a", body=body))) == (cls == "strong"), (parent, name)
        if parent is None:
            assert name_class(name) == cls, name


def test_a_surviving_secret_is_found():
    # Built at run time so no key-shaped literal sits in the source.
    jwt = "eyJ" + "h" * 12 + "." + "p" * 12 + "." + "s" * 12
    opaque = "Ab1" * 12
    cases = {
        "named query": _jsonl("https://x.example/a?" + "ses" + "sion=" + "abc123"),
        "jwt": _jsonl("https://x.example/a?id=1", body={"note": "see " + jwt}),
        "opaque segment": _jsonl("https://x.example/files/" + opaque),
        "bearer": _jsonl("https://x.example/a", body={"msg": "Bear" + "er " + "q" * 20}),
        "header": _jsonl("https://x.example/a", {"x-api-" + "key": "v" * 10}),
        "body key": _jsonl("https://x.example/a", body={"pass" + "word": "hunter2"}),
        "prefix": _jsonl("https://x.example/a", body={"n": "gh" + "p_" + "A" * 24}),
    }
    for label, capture in cases.items():
        assert find_leaks(capture), f"{label}: not detected"
