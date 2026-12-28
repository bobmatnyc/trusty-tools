# page_capture_network capture file: entry schema

Schema as of trusty-browser 0.13.1 (#13580). The tool is `page_capture_network`.
A consumer can parse the file with this page alone.

Sources of truth, in `crates/trusty-browser/`:
`src/pages_netcap.rs` (settings, summary), `src/pages_netcap_file.rs` (file, caps),
`src/pages_netcap_redact.rs` (entry shape, broker redaction),
`src/pages_netcap_names.rs` and `src/pages_netcap_scan.rs` (name and URL rules),
`src/secret_names.rs`, `src/secret_text.rs` and `src/secret_edits.rs` (names and secret shapes in text), and `extension/netcapture.js` and
`extension/secret_text.js` (what the extension records and masks first).
When this page and the code differ, the code wins.

## File

- Default path: `~/.trusty-tools/trusty-browser/captures/<trace_id>.jsonl`.
- `trace_id` defaults to a random UUID. A caller may set it: 1 to 64 characters of `A-Za-z0-9._-`.
- `out_path` replaces the default. It must be absolute and end in `.jsonl`.
- The `out_path` parent directory must already exist, be owned by the caller, and carry no group or other permission bits.
- A path through a symlink owned by a non-root user is refused.
- The file mode is 0600. The default directory is created with mode 0700.
- The file is opened with `O_CREAT | O_EXCL | O_NOFOLLOW`. An existing file is never overwritten or appended to.
- Each call writes one new file. Repeated calls are never merged.
- Any failure removes the partial file. A capture that returns an error leaves no file.
- The format is JSON Lines: one JSON object per line, each ending in `\n`.

## Lines

The file has no header line and no trailer line. Every line is one network entry.
One entry holds the request and its response together.
The summary reply, not the file, reports totals and truncation.

## Entry fields

Every field is always present. Optional fields hold `null` when they have no value.

| Field | Type | Null? | Meaning |
|---|---|---|---|
| `trace_id` | string | no | The capture's trace id. Equal on every line. |
| `seq` | integer | no | Position of the entry in the capture, from 0. A gap means the broker dropped an entry. |
| `target` | string | no | Where the request ran: `tab` (top document), `iframe` (child or cross-origin frame), or `worker`. |
| `method` | string | no | HTTP method, upper case, at most 16 characters. |
| `url` | string | no | Redacted URL. Scheme is `http`, `https`, `ws` or `wss`. |
| `resource_type` | string | yes | The browser's resource type, such as `XHR`, `Fetch`, `Document`. |
| `status` | integer | yes | HTTP status. Null when no response arrived. |
| `status_text` | string | yes | HTTP status text, scrubbed. |
| `mime_type` | string | yes | Response MIME type. Null when absent or malformed. |
| `request_headers` | object | yes | Header name to string value. Redacted. |
| `response_headers` | object | yes | Header name to string value. Redacted. |
| `request_body` | string | yes | Redacted request body text. Kept only for JSON, with `include_bodies`. |
| `response_body` | string | yes | Redacted response body text. Same rule. |
| `body_skipped` | string | yes | Why a body is missing. See Body rules. |
| `body_truncated` | boolean | no | True when a body was lost to size or a read failure. |
| `encoded_bytes` | integer | yes | Bytes transferred over the wire. Null when the request failed. |
| `started_ms` | number | no | Milliseconds from the first recorded request to this request's start. One decimal. |
| `duration_ms` | number | yes | Milliseconds from request start to finish or failure. One decimal. Null if it never finished. |
| `failed` | string | yes | The browser's error text, at most 128 characters, when the request failed. Else null. |

A body field holds JSON as text inside a JSON string. Parse it a second time.

Example entry, wrapped here for reading. In the file it is one line:

```json
{"trace_id":"pace-1","seq":3,"target":"iframe","method":"POST",
"url":"https://app.example.com/api/plans?week=2026-W51&token=[REDACTED]",
"resource_type":"Fetch","status":200,"status_text":"","mime_type":"application/json",
"request_headers":{"content-type":"application/json","authorization":"[REDACTED]"},
"response_headers":{"content-type":"application/json","set-cookie":"[REDACTED]"},
"request_body":"{\"planId\":42}","response_body":"{\"rows\":[{\"id\":7,\"sessionKey\":\"[REDACTED]\"}]}",
"body_skipped":null,"body_truncated":false,"encoded_bytes":812,
"started_ms":120.4,"duration_ms":88.1,"failed":null}
```

## Redaction

The extension masks each entry first. The broker rebuilds and masks it again before it writes.
The broker keeps only the fields above and refuses an entry of the wrong type, which removes the file.

### Marker

A masked value is replaced by the exact string `[REDACTED]`.
In JSON bodies the masked value becomes a string, even when it was a number or object.
In URLs the marker replaces the value: `name=[REDACTED]`. A masked path segment or bare word becomes `[REDACTED]`.
Some header values and text fields are masked in part: only the secret span becomes `[REDACTED]`.

### Name rule

A name is lowercased and every character that is not a letter or digit is removed. `X-Api.Key` becomes `xapikey`.
Names are also split into segments at separators and camelCase boundaries.

| Class | Rule | Examples | Effect |
|---|---|---|---|
| Strong, substring | Normalized name contains: `token`, `secret`, `passw`, `passphrase`, `auth`, `session`, `sessid`, `connectsid`, `csrf`, `xsrf`, `cookie`, `apikey`, `credential`, `privatekey`, `jwt`, `signature`, `ticket`, `saml`, `relaystate`, `bearer`, `totp`, `hmac`, `pswd`, `pword`, `codeverifier`, `assertion`, `securitycode`, `verificationvalue` | `authToken`, `x-session-id` | Value always masked. |
| Strong, short | The whole name, or its first or last segment, is: `pw`, `pin`, `sid`, `otp`, `psk`, `tkn`, `pass`, `pwd`, `sess`, `mfa`, `sig`, `sso`, `refresh`, `cvc`, `cvc2`, `cvv`, `cvv2`, `csc` | `user_pin`, `sid` | Value always masked. |
| Strong, whole | The whole normalized name is `pan` or `primaryaccountnumber` | `PAN` | Value always masked. |
| Strong, card | The name closes with a card word (`card`, `cards`, `cc`, `creditcard`, `debitcard`, `bankcard`, `paymentcard`) and a card field, taken from its last three segments, segments of digits only left out | `cc-number`, `billingCardNumber`, `cc-exp-month`, `card[number]`, `payment_method_data[card][number]`, `cards[0][number]`, `card_number_1` | Value always masked. |
| Strong, in a card object | The whole name is a card field and the JSON key directly above closes with a card word, alone or with `s`, `detail`, `details`, `info` or `data`; or the object has a security code key of its own | `number` in `{"card":{"number":…}}` and in `{"number":…,"cvc":…}` | Value always masked. |
| Weak | Same short-name match for `key`, `code`, `access` | `key`, `access_code` | Masked unless the value is a plain word. |

The card fields are:

- number: `number`, `no`, `num`, `pan`
- security code: `cvc`, `cvc2`, `cvv`, `cvv2`, `csc`
- expiry: `validthru`; `exp` alone or with `date`, `month`, `year`, `mm` or `yy`; `expire` alone or with `date`; `expires`; `expiry` or `expiration` alone or with `date`, `month` or `year`

A list passes its key on to its objects, so `cards` covers `{"cards":[{"number":…}]}`.
An object is also a card object when one of its own keys, normalized, is exactly `cvc`, `cvc2`, `cvv`, `cvv2`, `csc`, `securitycode` or `verificationvalue`, in any key order.
A bare `number`, `exp`, `exp_month` or `expiry` anywhere else keeps its value, and so does `cid`. Without a security code key of its own, a deeper object (`card.details`) and an object whose key names no card are not card objects; a security code key one level higher or deeper does not count, nor do the entries of a `{"name":…,"value":…}` list.
In free text the value of a strong name runs to the end of its line, its closing quote or the next `&name=`.

A plain word is a short word of letters, digits, `_`, `-` or `.`, with at least one letter, such as `example`. Any other value under a weak name is masked, except a number.

Known limit: over-redaction. The substring rule matches inside ordinary names.
`author`, `authorName`, `ticketCount`, `sessionLength` and `signatureCount` lose their values.
The rule favors a missed data value over a leaked secret. No allow list exists as of 0.13.1.

### Where the rule applies

- **Headers.** A value is masked whole when the name is `authorization`, `proxy-authorization`, `cookie`, `set-cookie`, `x-api-key`, or `sec-websocket-protocol`.
  It is also masked when the name is Strong, or its last segment is `key`.
  A header named in `referer`, `location`, `content-location`, `origin` or `:path` is masked like a URL.
  Every other header value is scrubbed as text (below).
- **URLs.** User info and the fragment are dropped, with no marker.
  A query value or `;name=value` path parameter is masked when its decoded name is secret under the rules above.
  A value is also masked when it is a JWT or an opaque token: a long random string of base64url characters.
  A path segment of that shape is masked. IDs, dates and slugs stay.
  Known credential shapes (`ghp_`, `AKIA`, `sk-`, `sk_live_`, `AIza`, long hex strings) are masked anywhere in the URL.
- **JSON bodies.** A value under a secret key is masked, at any depth.
  In an object with a name field (`name`, `key`, `id`, `field`, `param`, `setting`, `label`, `header`, `k`) holding a secret name, the value field (`value`, `val`, `v`, `data`, `text`, `content`) is masked.
  In a two-element array, the second element is masked after a secret name.
  A string holding a JSON object or array is parsed and masked inside, to a fixed depth.
- **Free text** (string values, header values, `status_text`). It is scrubbed for URLs, JWTs, `name=value` or `name: value` pairs with a secret name (a bracketed name included, plain or percent-encoded), `Bearer` and `Basic` credentials, and known credential shapes.
  It also loses values after a strong name and a space, PEM private keys, payment card numbers, what follows `scheme://` for a scheme other than the web's, and long unnamed random strings. A UUID, a commit ID or a relative path with capital letters inside a sentence counts as one.

Masking knows names and patterns only: unnamed secrets and personal data can still pass.

The summary's `redactions` object counts masked positions: `headers`, `query`, `body_keys`.

## Body rules

- Bodies are kept only when the call sets `include_bodies: true` and a `url_filter`. The broker refuses `include_bodies` without `url_filter`.
- `url_filter` is a substring of origin plus path. The query and fragment are not matched. A non-matching request is not recorded at all.
- Only JSON bodies are kept: `application/json` or a `*/*+json` type. The type comes from the response `mime_type`, or the request `Content-Type`.
- A response body is read after the request finishes. A leading `)]}'` line is stripped before parsing.
- `max_body_bytes` defaults to and may not exceed 2 MiB (2097152). The limit applies after masking.
- A body over the limit is dropped whole, never cut. Text over twice the limit is dropped unscanned.
- A body field that is not kept is `null`. The reason is in `body_skipped`.
- `body_skipped` holds one reason per entry, shared by request and response. A `not_json` reason never replaces an earlier one.

| `body_skipped` | `body_truncated` | Meaning |
|---|---|---|
| `null` | false | Nothing skipped. A kept body is present, or the request had no body. |
| `not_requested` | false | The call did not set `include_bodies`. |
| `not_json` | false | The MIME type is not JSON. |
| `binary` | false | The browser returned base64 content. |
| `unparsed` | false | The JSON did not parse, or nests deeper than 100 levels. |
| `too_large` | true | The masked body exceeds `max_body_bytes`. |
| `unavailable` | true | The body read did not finish in time, or the capture had already stopped recording. |
| `budget` | true | The capture had buffered 24 MiB of body text already. |
| `filtered` | false | Accepted from the extension. The 0.13.1 extension does not emit it. |

The 24 MiB `budget` is the extension's buffer, above the 20 MB file cap.
A failed request has no response body and no `body_skipped` mark.

## Caps

| Cap | Value | Effect |
|---|---|---|
| Window | `window_ms` 0 to 60000, default 10000 | The capture ends at the window. `until` may end it sooner: `idle` (1 s with nothing in flight), `navigation` (top load), or `window`. |
| Entries | 2000 per file | Later requests are not recorded. `truncated` is true. |
| File size | 20 MiB (20971520 bytes) | The next entry that would pass the cap, and all after it, are not written. `truncated` is true. |
| Body | 2 MiB per body | Dropped whole. `body_truncated` is true. |

`reload` defaults to false. It loses unsaved input, and a form result page answers `ReloadRefused` and is not reloaded (#14546). A page that loads on user action needs repeated calls.

### Summary reply

The tool returns this object and never returns an entry, URL, header or body:

```json
{"ok":true,"path":"/Users/me/.trusty-tools/trusty-browser/captures/pace-1.jsonl",
"entries":412,"bytes":3180442,"truncated":false,
"redactions":{"headers":96,"query":31,"body_keys":14}}
```

`entries` and `bytes` describe the file. `truncated` is true when any entry was dropped
for the entry or file cap, or any entry has `body_truncated: true`.

## Not captured

- WebSocket and server-sent event frames. A WebSocket upgrade request appears as an entry; its frames do not.
- Request and response bodies that are not JSON.
- Requests whose URL is not `http`, `https`, `ws` or `wss`.
- Requests that do not match `url_filter`.
- Anything outside the leased tab, its child frames and its workers.

## Versioning

This schema is as of trusty-browser 0.13.1. The field list is the keys built in
`entry()` in `src/pages_netcap_redact.rs`. Re-read that function and the name tables
in `src/pages_netcap_names.rs` after a trusty-browser release.
