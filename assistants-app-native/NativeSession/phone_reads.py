"""The settings a paired phone may read: usage costs, the profile, one assistant's sign-ins (#14339).

Why: a phone shows these settings and never changes them, so its reads need their own exact
routes and must not widen the Mac's owner-only configuration routes in gateway.py.
What: ``matches`` names the only three requests. ``serve`` checks the phone's signed session,
reads one fixed local address and answers with a new object built from named fields. Any other
upstream status, shape or size is a short fixed refusal. Nothing the phone sends reaches the
upstream except a checked time zone or assistant id.
Test: ``test_phone_reads``.
"""

import contextlib
import http.client
import json
import re
from urllib.parse import urlencode
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

import gateway

USAGE_PATH = "/api/usage"
CONFIG_READ = re.compile(gateway.config_prefix + rf"(?:settings/profile|({gateway.config_instance})/sign-ins)")
SESSION = re.compile(r"[a-f0-9]{64}")
# Pattern of the domain that every published Funnel name ends in.
FUNNEL_DOMAIN = r"ts\.net"
REQUEST_LIMIT = 1024
CONFIG_LIMIT = 64 * 1024
USAGE_LIMIT = 4 * 1024 * 1024
# Longer than the console's own 20 s limit on one settings read.
UPSTREAM_TIMEOUT = 30
UNAVAILABLE = (503, "unavailable", "This information is unavailable right now.")
NOT_FOUND = (404, "not_found", "This information has not been set up.")
# The upstream cause is free text, so the phone gets fixed words for each known state.
SIGN_IN_CAUSES = {
    "signed_in": None,
    "sign_in_needed": "Sign in to this account on your Mac.",
    "unavailable": "Check this account on your Mac.",
}


def matches(method, path):
    """True for exactly the three reads. Usage is a POST because its body carries the time zone."""
    return (method == "POST" and path == USAGE_PATH) or (method == "GET" and CONFIG_READ.fullmatch(path) is not None)


def _text(value, pattern=None):
    if not isinstance(value, str) or (pattern and not re.fullmatch(pattern, value)):
        raise ValueError("Unexpected text field")
    return value


def _count(value):
    if type(value) is not int or not 0 <= value < 2**63:
        raise ValueError("Unexpected number field")
    return value


def _items(value, kind):
    if not isinstance(value, kind):
        raise ValueError("Unexpected container")
    return value


def usage_fields(data, zone):
    """The usage report's named fields; ValueError or KeyError for any other shape."""
    if data["zone"] != zone:
        raise ValueError("Unexpected time zone")
    result = {
        "zone": zone,
        "assistants": {_text(key, gateway.segment): _text(name)
                       for key, name in _items(data["assistants"], dict).items()},
        "missing": [_text(item, gateway.segment) for item in _items(data["missing"], list)],
        "excluded": _count(data["excluded"]),
        "rows": [{
            "day": _text(row["day"], r"[0-9]{4}-[0-9]{2}-[0-9]{2}"),
            "assistant": _text(row["assistant"], gateway.segment),
            "thread": _text(row["thread"]),
            "title": _text(row["title"]),
            **{key: _count(row[key]) for key in ("requests", "tokens", "nanos", "unpriced")},
        } for row in _items(data["rows"], list)],
    }
    if "unmetered" in data:  # an older chat service does not send it
        result["unmetered"] = _count(data["unmetered"])
    return result


def profile_fields(data):
    """The profile's named fields. ``revision`` is left out: only a write needs it."""
    result = {key: _text(data[key]) for key in ("name", "created_at")}
    for key in ("email", "timezone", "location", "preferred_model"):
        value = data.get(key)
        result[key] = None if value is None else _text(value)
    return result


def sign_in_fields(data, assistant):
    """Each account's provider, name and state, for the assistant that was asked for."""
    if data["instance"] != assistant:
        raise ValueError("Unexpected assistant")
    return {"instance": assistant, "accounts": [{
        "provider": _text(row["provider"]),
        "identity": _text(row["identity"]),
        "state": _text(row["state"]),
        "cause": SIGN_IN_CAUSES[row["state"]],  # an unknown state is a KeyError
    } for row in _items(data["accounts"], list)]}


def requested_zone(body):
    """The IANA zone in ``{"zone": name}``; ValueError for any other body."""
    try:
        fields = json.loads(body)
        if not isinstance(fields, dict) or fields.keys() != {"zone"}:
            raise ValueError("Expected a zone")
        zone = fields["zone"]
        if not isinstance(zone, str) or len(zone) > 128:
            raise ValueError("Expected a zone name")
        ZoneInfo(zone)
    except (ZoneInfoNotFoundError, OSError, RecursionError) as error:
        raise ValueError("Unknown time zone") from error
    return zone


def _constant(name):
    raise ValueError("Not JSON: " + name)


def read_json(port, path, limit, origin=None, body=None):
    """GET one fixed local path, or POST ``body`` to it; returns (status, object). No redirect is followed.

    ValueError for more than ``limit`` bytes, for bytes that are not JSON, or for JSON that is
    not an object.
    """
    headers = {"Accept": "application/json"}
    if origin is not None:
        headers["Origin"] = origin
    if body is not None:
        headers["Content-Type"] = "application/json"
    with contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=UPSTREAM_TIMEOUT)) as conn:
        conn.request("GET" if body is None else "POST", path, body, headers)
        reply = conn.getresponse()
        raw = reply.read(limit + 1)
        if len(raw) > limit:
            raise ValueError("Answer too large")
        return reply.status, _items(json.loads(raw, parse_constant=_constant), dict)


def answer(chat_port, path, zone):
    """(status, object) for one admitted read. Every failure is a fixed refusal, never data."""
    status, kind, message = UNAVAILABLE
    try:
        if zone is not None:
            code, data = read_json(chat_port, "/api/usage?" + urlencode({"zone": zone}), USAGE_LIMIT)
        else:
            port = gateway.local_console_port(chat_port)
            # #14320: the console's reads need its own Origin, never one the phone sent.
            code, data = read_json(port, path, CONFIG_LIMIT, f"http://127.0.0.1:{port}")
        if code == 200:
            if zone is not None:
                return 200, usage_fields(data, zone)
            assistant = CONFIG_READ.fullmatch(path)[1]
            return 200, sign_in_fields(data, assistant) if assistant else profile_fields(data)
        if code == 404 and data.get("kind") == "not_found":
            status, kind, message = NOT_FOUND
    except (OSError, http.client.HTTPException, ValueError, KeyError, TypeError, RecursionError):
        pass  # the fixed refusal below; the cause may hold upstream text, so it is not repeated
    return status, {"error": message, "kind": kind}


def own_address(headers):
    """True for a request to this gateway's own address that no web page sent.

    The app sends no Origin. Host is loopback or the published Funnel name.
    """
    hosts = headers.get_all("Host", [])
    return headers.get("Origin") is None and len(hosts) == 1 and re.fullmatch(
        rf"(127\.0\.0\.1|localhost|([a-z0-9-]+\.)+{FUNNEL_DOMAIN})(:[0-9]{{1,5}})?", hosts[0].lower()) is not None


def admit(handler, limit):
    """The body of a request that may be answered; None when a refusal was sent (#14392: shared with okg_reads).

    What: 401, 409 as the other signed routes; 403 for another Host or any Origin; 413 for a body
    over ``limit``; 400 for one without a plain length, or for any body when ``limit`` is 0.
    Test: ``test_phone_reads.RefusalTests``, ``test_okg_reads.RefusalTests``.
    """
    # http.server folds a leading "//" into "/"; only the exact path that was sent is a route.
    if handler.requestline.split()[1] != handler.path:
        return handler.send_error(404)
    if not SESSION.fullmatch(handler.headers.get("X-TA-Session", "")):
        handler.log_fail = "malformed"
        return handler.send_error(401)
    if not own_address(handler.headers):
        handler.log_fail = "origin"
        return handler.send_error(403)
    length = handler.headers.get("Content-Length", "0")
    if handler.headers.get("Transfer-Encoding") or not re.fullmatch(r"[0-9]{1,9}", length):
        handler.log_fail = "size"
        return handler.send_error(400)
    if int(length) > limit:
        handler.log_fail = "size"
        return handler.send_error(413 if limit else 400)
    body = handler.rfile.read(int(length))
    try:
        status = handler.authenticate(body)
    except (TypeError, ValueError, gateway.InvalidSignature):
        status = 401
    return body if status == 200 else handler.send_error(status)


def reply(handler, status, data):
    """Send one JSON answer. The session is checked again here, so a phone revoked meanwhile gets no data."""
    if not handler.may_deliver():
        handler.log_fail = "expired"
        status, data = 401, json.dumps({"error": "This session has ended.", "kind": "session"}).encode()
    with contextlib.suppress(OSError):  # a revoked or closed connection takes no answer
        handler.send_response(status)
        handler.send_header("Content-Type", "application/json")
        handler.send_header("Cache-Control", "no-store")
        handler.send_header("Content-Length", str(len(data)))
        handler.end_headers()
        handler.wfile.write(data)


def serve(handler):
    """Answer one matched request on ``mobile_gateway.MobileGateway``.

    What: the refusals of ``admit``, 400 for a body that names no time zone, else the answer.
    Test: ``test_phone_reads.RefusalTests``, ``test_phone_reads.UpstreamTests``.
    """
    usage = handler.path == USAGE_PATH
    body = admit(handler, REQUEST_LIMIT if usage else 0)
    if body is None:
        return
    try:
        zone = requested_zone(body) if usage else None
    except ValueError:
        return handler.send_error(400)
    status, result = answer(handler.upstream_port, handler.path, zone)
    reply(handler, status, json.dumps(result).encode())
