# #14140: wire helpers of the trusty-cloud signer: SigV4, masking, Ergo usage and the event stream.
"""SigV4 signing, error masking and Ergo token metering for tc_signer.py (#14140).

Why: split from tc_signer.py to keep each file under the 500-line cap; these parts touch no socket or state.
What: sign(), masked()/masked_body(), read_usage()/cost_of()/worst_case()
for Converse usage of us.amazon.ergo-1.0, and StreamUsage, which reads the usage from event-stream bytes.
Test: tests/test_tc_signer.py
"""
from __future__ import annotations

import binascii
import hashlib
import hmac
import json
import re
import struct
import urllib.parse
from decimal import Decimal
from typing import Any

# USD per 1M tokens, Bedrock US profile. Source: crates/trusty-code/src/perf/pricing.rs:61-66 (#12714, #12453).
# Ergo has one cache-write rate (30-minute cache), so every cache write is priced at it.
PRICE = {"input": Decimal("1.10"), "output": Decimal("3.30"), "cache_read": Decimal("0.033"),
         "cache_write": Decimal("1.375")}
CONTEXT_TOKENS = 1_000_000       # the Ergo window trusty-code sizes (#12518)
ASSUMED_MAX_OUTPUT = 128_000     # not published; used only when a request sets no maxTokens
HIDDEN_TOKENS = 2_000            # tokens the service may add itself; an allowance
MAX_BODY = 4 * 1024 * 1024       # bytes
MAX_FRAME = 32 * 1024 * 1024
UNRESERVED = "-_.~"
MASK = "[masked]"
# An ARN up to the next space or quote, a 12-digit number, or an AWS key or role id.
PRIVATE = re.compile(r"""(?i:arn(?::|%3A)aws)[^\s"'<>]*[^\s"'<>.,;:)\]]|(?<!\d)\d{12}(?!\d)"""
                     r"|(?:AKIA|ASIA|ABIA|ACCA|AROA|AIDA)[A-Z0-9]{12,}")


def _hmac(key: bytes, msg: str) -> bytes:
    return hmac.new(key, msg.encode("utf-8"), hashlib.sha256).digest()


def canonical_uri(path: str) -> str:
    """The path as received, encoded once more, as botocore does for every service but S3."""
    return urllib.parse.quote(path or "/", safe="/~")


def canonical_query(query: str) -> str:
    pairs = urllib.parse.parse_qsl(query, keep_blank_values=True)
    enc = [(urllib.parse.quote(k, safe=UNRESERVED), urllib.parse.quote(v, safe=UNRESERVED)) for k, v in pairs]
    return "&".join(f"{k}={v}" for k, v in sorted(enc))


def sign(method: str, host: str, path: str, query: str, body: bytes, access_key: str, secret_key: str,
         token: str | None, region: str, service: str, amz_date: str) -> dict[str, str]:
    """Headers that SigV4-sign one request.

    Postcondition: the authorization header names the credential scope (date, region, service) of amz_date.
    """
    assert len(amz_date) == 16 and amz_date.endswith("Z"), "amz_date must be YYYYMMDDTHHMMSSZ"
    date = amz_date[:8]
    headers = {"host": host, "x-amz-date": amz_date}
    if token:
        headers["x-amz-security-token"] = token
    names = sorted(headers)
    canonical_headers = "".join(f"{n}:{' '.join(headers[n].split())}\n" for n in names)
    signed = ";".join(names)
    creq = "\n".join([method.upper(), canonical_uri(path), canonical_query(query), canonical_headers, signed,
                      hashlib.sha256(body).hexdigest()])
    scope = f"{date}/{region}/{service}/aws4_request"
    sts = "\n".join(["AWS4-HMAC-SHA256", amz_date, scope, hashlib.sha256(creq.encode("utf-8")).hexdigest()])
    k = _hmac(_hmac(_hmac(_hmac(("AWS4" + secret_key).encode("utf-8"), date), region), service), "aws4_request")
    sig = hmac.new(k, sts.encode("utf-8"), hashlib.sha256).hexdigest()
    out = dict(headers)
    out["authorization"] = f"AWS4-HMAC-SHA256 Credential={access_key}/{scope}, SignedHeaders={signed}, Signature={sig}"
    assert out["authorization"].count(f"/{date}/{region}/{service}/aws4_request") == 1
    return out


def masked(value: Any, secrets: tuple[str, ...]) -> Any:
    """*value* (text or parsed JSON) with ARNs, account ids, key ids and the credentials masked."""
    if isinstance(value, dict):
        return {masked(k, secrets): masked(v, secrets) for k, v in value.items()}
    if isinstance(value, list):
        return [masked(v, secrets) for v in value]
    if type(value) is int:
        return MASK if PRIVATE.search(str(value)) else value
    if not isinstance(value, str):
        return value
    for s in secrets:
        value = value.replace(s, MASK)
    return PRIVATE.sub(MASK, value)


def masked_body(data: bytes, secrets: tuple[str, ...]) -> bytes:
    try:
        old = json.loads(data)
        new = masked(old, secrets)
        return data if new == old else json.dumps(new).encode()
    except (ValueError, RecursionError):
        return masked(data.decode("latin-1"), secrets).encode("latin-1")


class Unreadable(Exception):
    """The token usage cannot be read. Carries a fixed code only, never content."""


def _count(v: Any) -> int:
    if type(v) is not int or v < 0:
        raise Unreadable("usage_malformed")
    return v


def _empty(v: Any) -> bool:
    if isinstance(v, (dict, list)):
        return all(_empty(x) for x in (v.values() if isinstance(v, dict) else v))
    return not v


def read_usage(usage: Any) -> dict[str, int]:
    """Token counts by PRICE key from one Converse usage object. Raises Unreadable unless every field is understood."""
    if not isinstance(usage, dict):
        raise Unreadable("usage_missing")
    u = {k: v for k, v in usage.items() if v is not None}
    for name in ("cacheReadInputTokens", "cacheWriteInputTokens"):   # Bedrock may send ...TokenCount too
        if u.pop(name[:-1] + "Count", u.get(name, 0)) != u.get(name, 0):
            raise Unreadable("usage_inconsistent")
    n_in, n_out = _count(u.pop("inputTokens", None)), _count(u.pop("outputTokens", None))
    read, write = _count(u.pop("cacheReadInputTokens", 0)), _count(u.pop("cacheWriteInputTokens", 0))
    details = u.pop("cacheDetails", [])
    if not isinstance(details, list) or any(not isinstance(d, dict) or set(d) != {"ttl", "inputTokens"}
                                            or not isinstance(d["ttl"], str) for d in details):
        raise Unreadable("usage_unknown_field")
    if sum(_count(d["inputTokens"]) for d in details) > write:
        raise Unreadable("usage_inconsistent")
    if _count(u.pop("totalTokens", 0)) > n_in + n_out + read + write:
        raise Unreadable("usage_inconsistent")
    if not _empty(u):
        raise Unreadable("usage_unknown_field")
    return {"input": n_in, "output": n_out, "cache_read": read, "cache_write": write}


def cost_of(tokens: dict[str, int]) -> Decimal:
    return sum((n * PRICE[k] for k, n in tokens.items()), Decimal(0)) / 1_000_000


def worst_case(body: bytes, request: dict[str, Any]) -> Decimal:
    """The most one call can cost. A text token is at least one byte, so the body length bounds input; media counts
    as a full window. Every input token is priced at the highest input rate (cache write)."""
    inner = request.get("inferenceConfig")
    cap = inner.get("maxTokens") if isinstance(inner, dict) else None
    out = cap if type(cap) is int and cap > 0 else ASSUMED_MAX_OUTPUT
    media = any(f'"{k}"'.encode() in body for k in ("image", "document", "video"))
    n_in = CONTEXT_TOKENS if media else min(CONTEXT_TOKENS, len(body) + HIDDEN_TOKENS)
    return cost_of({"cache_write": n_in, "output": out})


class StreamUsage:
    """Reads the metadata usage from AWS event-stream bytes as they pass; keeps one unfinished frame only."""

    def __init__(self) -> None:
        self.buf, self.usage, self.done = bytearray(), None, False

    def feed(self, data: bytes) -> bytes:
        """The frames now complete and sound. An error event raises, so no part of it is passed on."""
        self.buf += data
        passed = bytearray()
        while len(self.buf) >= 12:
            total, hlen, crc = struct.unpack(">III", self.buf[:12])
            if binascii.crc32(self.buf[:8]) != crc or not 16 + hlen <= total <= MAX_FRAME:
                raise Unreadable("stream_malformed")
            if len(self.buf) < total:
                break
            frame = bytes(self.buf[:total])
            del self.buf[:total]
            if binascii.crc32(frame[:-4]) != struct.unpack(">I", frame[-4:])[0]:
                raise Unreadable("stream_malformed")
            try:
                self._event(self._headers(frame[12:12 + hlen]), frame[12 + hlen:-4])
            except (ValueError, KeyError, IndexError, struct.error, AttributeError, TypeError):
                raise Unreadable("stream_malformed") from None
            passed += frame
        return bytes(passed)

    @staticmethod
    def _headers(raw: bytes) -> dict[str, str]:
        out, i = {}, 0
        while i < len(raw):
            n = raw[i]
            name, kind = raw[i + 1:i + 1 + n].decode(), raw[i + 1 + n]
            size = struct.unpack(">H", raw[i + 2 + n:i + 4 + n])[0]
            if kind != 7:                                              # Bedrock sends string headers only
                raise ValueError
            out[name] = raw[i + 4 + n:i + 4 + n + size].decode()
            i += 4 + n + size
        return out

    def _event(self, headers: dict[str, str], payload: bytes) -> None:
        if headers.get(":message-type") != "event":
            raise Unreadable("stream_error_event")
        if headers[":event-type"] == "metadata":
            if self.done:
                raise Unreadable("stream_malformed")
            self.usage, self.done = json.loads(payload).get("usage"), True

    def result(self) -> Any:
        if not self.done:
            raise Unreadable("stream_cut_off")
        return self.usage
