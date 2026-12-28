// Network capture for page_capture_network (#13580; DOC-97 4.8 and 7.5 as amended for this tool).
// Why: a consumer needs the JSON data a signed-in page loads, child and cross-origin iframes included, without the
//   capture reaching the agent or keeping a credential. The capture is written to a private file by the
//   broker, and only JSON bodies are kept (form, multipart and text bodies carry credentials and no consumer
//   data), so this file buffers it and hands it over under the 1 MiB frame.
// What: `capture` checks the lease's document, takes the tab's debugger turn (TrustyEmulation.claim, which refuses
//   DebuggerBusy rather than hang), enables Network on the tab and, through Target.setAutoAttach {flatten:true}, on
//   every child iframe and worker session, optionally reloads (#14546: never a form result), and records until `until` (idle, the top load, or
//   the window). Every entry is redacted here first, by the rules src/pages_netcap_names.rs and
//   src/pages_netcap_scan.rs mirror: denied headers masked; URLs keep IDs, dates and slugs and lose secret-named
//   query and path-parameter values, JWTs and opaque tokens; only JSON bodies are kept (others are "not_json"),
//   masked whole under secret names (normalized; short names as whole segments; key/code/access only over a
//   non-plain value), in name/value pairs and inside JSON strings, then dropped as "too_large" past
//   max_body_bytes, never cut. A body read unsettled after BODY_WAIT is marked "unavailable" and truncated, and an
//   attachment another command replaced ends the capture as `debugger_lost`. The finally block disables what it
//   enabled, detaches the child sessions and ends the turn on every exit path. `fetch` hands the buffer over in
//   batches, and an entry over one batch in `part` slices; the broker redacts each entry again before it writes.
//   Top-level code touches no `chrome` API.
//   #14102: the exact values of active extra request headers are masked first (header_masks.js), since a rule
//   here can cut a value and nobody recognises the rest. secret_text.js holds the shapes masked in free text.
// Test: tests/js/netcapture.test.mjs; #14102: tests/extension/test_header_masks.mjs; text: tests/js/secret_text.test.mjs.
globalThis.TrustyNetCapture = (() => {
  const {watch, none} = globalThis.TrustyHeaderMasks;
  const {unmasked, edit, changes, cover, joined, each, keyedSpans, pem, otherUrls, prefixed, cards, coded, opaque, longHex, common} = globalThis.TrustySecretText;
  const MASK = "[REDACTED]";
  // #13580 R5: a kept body is at most 2 MiB; raw text over SCAN_CAP is dropped unscanned (R2).
  const MAX_WINDOW = 60000, MAX_BODY = 2 * 1024 * 1024, MAX_ENTRIES = 2000, MAX_FILTER = 512;
  const SCAN_CAP = 2 * MAX_BODY;
  // Bytes of body text one capture buffers; past it a body is skipped as "budget". The broker's file cap is 20 MB.
  const BUDGET = 24 * 1024 * 1024;
  // Largest batch, in frame bytes (wire()), so the reply stays under the 1 MiB native frame (as CAPTURE_BUDGET).
  const BATCH = 700000;
  // #13580 R5: UTF-16 units of an entry's JSON text per `part` reply; Chrome's frame writer turns one unit into at
  //   most 6 bytes (`<` as <), so a part stays under 900 KB. MAX_PART is the longest entry text sent in parts.
  const PART = 150000, MAX_PART = 12 * 1024 * 1024;
  // `until:"idle"` ends after this long with no request in flight; body reads get at most BODY_WAIT after the end.
  const IDLE_MS = 1000, BODY_WAIT = 3000, STEP = 100;
  // #14546: how long Chrome may take to arm the check of a reload, and then to show the reload's request.
  const GATE_WAIT = 5000;
  // #12983: how long the teardown of a stopped capture may wait in all. It is longer than emulation.js RESET_WAIT, so
  //   the next command does not share an attachment that a reset is about to detach, and with the END_WAITs of a
  //   header release it stays inside TURN_WAIT.
  const STOP_WAIT = 800;
  // The `next` of each ReloadRefused `cause`. Each refusal keeps the page, except that `unconfirmed` cannot tell.
  const RELOAD_NEXT = {
    form_result:"This page is the result of a submitted form, and a reload would send the form again. Nothing was sent. " +
      "Capture with reload=false, or open the page's address with page_navigate and capture that page",
    unsaved_input:"The page asks before it is left, often because of unsaved input. Its dialog was closed and the page " +
      "kept. Ask the user first, or capture with reload=false",
    unconfirmed:"Chrome did not show whether the reload would send a form again, so it was stopped, and so was any form " +
      "the page sent at that moment. Read the page with page_read, then capture with reload=false or open its address " +
      "with page_navigate"};
  // A finished capture the broker never fetched is dropped after KEEP_MS.
  const KEEP_MS = 120000;
  const UNTIL = ["idle", "navigation", "window"];
  const TARGETS = {iframe:"iframe", worker:"worker"};
  const DENIED = ["authorization", "proxy-authorization", "cookie", "set-cookie", "x-api-key", "sec-websocket-protocol"];
  // #13580 R3: a normalized name holding a part is a secret; a SHORT or WEAK name only as the whole name or its
  //   first or last segment; a WEAK name's value only when it is not a plain word (R6).
  const PARTS = ["token", "secret", "passw", "passphrase", "auth", "session", "sessid", "connectsid", "csrf", "xsrf",
    "cookie", "apikey", "credential", "privatekey", "jwt", "signature", "ticket", "saml", "relaystate", "bearer", "totp",
    "hmac", "pswd", "pword", "codeverifier", "assertion", "securitycode",
    "verificationvalue"];
  const SHORT = ["pw", "pin", "sid", "otp", "psk", "tkn", "pass", "pwd", "sess", "mfa", "sig", "sso", "refresh",
    "cvc", "cvc2", "cvv", "cvv2", "csc"];
  const WEAK = ["key", "code", "access"];
  // #14496: card names. WHOLE: strong only as the whole normalized name. A CARD word and one of CARD_FIELDS closing
  //   a name is strong (`cc-exp`, `billingCardNumber`, `card[number]`); a CARD_FIELDS name alone is strong only
  //   directly in a card object: its key closes with a CARD word and one of CARD_HOLDS, or one of its own keys is
  //   exactly one of CARD_CODES, normalized.
  const WHOLE = ["pan", "primaryaccountnumber"];
  const CARD = ["card", "cards", "cc", "creditcard", "debitcard", "bankcard", "paymentcard"];
  const CARD_FIELDS = ["number", "no", "num", "pan", "cvc", "cvc2", "cvv", "cvv2", "csc", "validthru",
    "exp", "expdate", "expmonth", "expyear", "expmm", "expyy", "expire", "expiredate", "expires",
    "expiry", "expirydate", "expirymonth", "expiryyear",
    "expiration", "expirationdate", "expirationmonth", "expirationyear"];
  const CARD_HOLDS = ["", "s", "detail", "details", "info", "data"];
  const CARD_CODES = ["cvc", "cvc2", "cvv", "cvv2", "csc", "securitycode", "verificationvalue"];
  // #13580 R4: a pair object's name fields and value fields; JSON inside a string is masked to STRING_DEPTH layers.
  const NAME_FIELDS = ["name", "key", "id", "field", "param", "setting", "label", "header", "k"];
  const VALUE_FIELDS = ["value", "val", "v", "data", "text", "content"];
  const STRING_DEPTH = 3;
  const URL_HEADERS = ["referer", "location", "content-location", "origin", ":path"];
  const WEB = /^(https?|wss?):\/\//i;
  // A parsed JSON body nested deeper than this is not redacted but dropped as "unparsed" (the broker's rule too).
  const MAX_DEPTH = 100;
  // #13580 R2: a JWT starts only where a base64url run starts, so a run of "eyJ" is tried once, not per offset.
  const JWT = /(?<![A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}(?:\.[A-Za-z0-9_-]*)?/g;
  const JWT_ONE = new RegExp(JWT.source), JWT_WHOLE = new RegExp(`^${JWT.source}$`);
  const URL_IN_TEXT = /\b(?:https?|wss?):\/\/[^\s"'<>`\\]+/gi;
  const XSSI = /^\s*\)\]\}'[^\n]*\n?/;
  // `name=value` or `name: value`, the name starting a word; whether it is a secret is decided per match.
  const KEYED = /(?<![A-Za-z0-9_.-])([A-Za-z0-9_.-]+)(["']?\s*[:=]\s*["']?)([^&;,"'}\]\s]+)/g;
  // #14496: the same for a bracketed name (`card[number]=`, `card%5Bnumber%5D=`), of at most 4 brackets (R2).
  const BRACKETED = /(?<![A-Za-z0-9_.-])([A-Za-z0-9_.-]+(?:(?:\[|%5[Bb])[A-Za-z0-9_.-]*(?:\]|%5[Dd])){1,4})(["']?\s*[:=]\s*["']?)([^&;,"'}\]\s]+)/g;
  const SCHEME = /\b(bearer|basic) +([^\s"',;]+)/gi;
  const flag = v => typeof v === "boolean";
  const spec = {
    window_ms:v => Number.isInteger(v) && v >= 0 && v <= MAX_WINDOW,
    until:v => UNTIL.includes(v), include_bodies:flag, reload:flag,
    url_filter:v => v === null || (typeof v === "string" && v.length >= 1 && v.length <= MAX_FILTER),
    max_body_bytes:v => Number.isInteger(v) && v >= 1 && v <= MAX_BODY,
  };
  const fetchSpec = {capture:v => typeof v === "string" && /^[0-9a-f]{32}$/.test(v),
    from:v => Number.isInteger(v) && v >= 0 && v <= MAX_ENTRIES,
    offset:v => Number.isInteger(v) && v >= 0 && v <= MAX_PART};
  const refuse = (error, fields = {}) => Object.assign(new Error(error), {fields});
  const encoder = new TextEncoder();
  const bytes = text => encoder.encode(text).length;
  // Bytes of `text` in a native frame: UTF-8, plus 5 for each character Chrome writes as a \uXXXX escape.
  const wire = text => bytes(text) + 5 * (text.match(/[<>&\u2028\u2029]/g)?.length ?? 0);
  const handle = () => [...crypto.getRandomValues(new Uint8Array(16))].map(b => b.toString(16).padStart(2, "0")).join("");
  // handle -> {grant, tab, entries, timer} of each finished capture; run -> {grant, tab, stopped} of each running one.
  const held = new Map(), running = new Set(), open = new Set();

  const normalize = name => String(name).replace(/[^A-Za-z0-9]/g, "").toLowerCase();
  const segments = name => String(name).replace(/([a-z0-9])(?=[A-Z])/g, "$1 ").split(/[^A-Za-z0-9]+/)
    .filter(Boolean).map(s => s.toLowerCase());
  const shortMatch = (name, norm, set) => {
    const s = segments(name);
    return set.includes(norm) || set.includes(s[0]) || set.includes(s[s.length - 1]);
  };
  // Do the last segments of `name` (at most 3, digits-only ones left out) join to a CARD word followed by one of `set`? (#14496)
  function cardTail(name, set) {
    const s = segments(name).filter(x => !/^[0-9]+$/.test(x)).slice(-3);
    return s.some((_, i) => {
      const tail = s.slice(i).join("");
      return CARD.some(c => tail.startsWith(c) && set.includes(tail.slice(c.length)));
    });
  }
  // "strong", "weak" or null (#13580 R3). #14496: `card` when the name sits directly in a card object.
  function nameClass(name, card = false) {
    const norm = normalize(name);
    if (!norm) return null;
    if (PARTS.some(p => norm.includes(p)) || shortMatch(name, norm, SHORT) || WHOLE.includes(norm) ||
      cardTail(name, CARD_FIELDS) || (card && CARD_FIELDS.includes(norm))) return "strong";
    return shortMatch(name, norm, WEAK) ? "weak" : null;
  }
  const plain = v => /^[A-Za-z0-9_.-]{1,15}$/.test(v) && /[A-Za-z]/.test(v);
  const masksText = (name, value) => { const c = nameClass(name); return c === "strong" || (c === "weak" && !plain(value)); };
  const secretJson = (name, value, card) => {
    const c = nameClass(name, card);
    return c === "strong" || (c === "weak" && typeof value === "string" && !plain(value));
  };
  const headerDenied = name => {
    const s = segments(name);
    return DENIED.includes(String(name).toLowerCase()) || nameClass(name) === "strong" || s[s.length - 1] === "key";
  };
  // #13580 R6: a JWT, or 32 or more base64url characters mixing upper, lower and digits (an opaque token).
  const tokenish = text => JWT_WHOLE.test(text) || (text.length >= 32 && /^[A-Za-z0-9_-]+$/.test(text) &&
    /[0-9]/.test(text) && /[A-Z]/.test(text) && /[a-z]/.test(text));
  const decode = t => t.replace(/\+/g, " ").replace(/%([0-9a-fA-F]{2})/g, (_, h) => String.fromCharCode(parseInt(h, 16)));
  // The finders below answer edits (secret_text.js). The masked part of `name=value` at `at`: the value when the decoded
  //   name is secret or the value token-shaped or holding a JWT, or a bare token-shaped word; null when it is kept.
  function pairEdit(pair, at) {
    const eq = pair.indexOf("="), end = at + pair.length;
    if (eq < 0) return tokenish(decode(pair)) ? [at, end] : null;
    if (eq === pair.length - 1) return null;
    const value = decode(pair.slice(eq + 1));
    return masksText(decode(pair.slice(0, eq)), value) || tokenish(value) || JWT_ONE.test(value) ? [at + eq + 1, end] : null;
  }
  // Drops user info and the fragment; masks secret query and `;name=value` values and token-shaped path segments
  //   and bare query words; keeps IDs, dates and slugs. `:path` (no scheme) is masked the same way. `scheme` answers
  //   where the host starts, or -1.
  const urlParts = scheme => url => {
    const edits = [], hash = url.indexOf("#"), end = hash < 0 ? url.length : hash;
    const mark = url.slice(0, end).indexOf("?"), base = url.slice(0, mark < 0 ? end : mark), host = scheme(base);
    let at = 0;
    if (host >= 0) {
      const slash = base.indexOf("/", host), user = base.lastIndexOf("@", slash < 0 ? base.length : slash - 1);
      if (user >= host) edits.push([host, user + 1, ""]);
      at = slash < 0 ? base.length : slash;
    }
    const pair = text => {
      const found = pairEdit(text, at);
      if (found) edits.push(found);
      at += text.length + 1;
    };
    for (const segment of base.slice(at).split("/")) {
      const [first, ...params] = segment.split(";");
      if (tokenish(decode(first))) edits.push([at, at + first.length]);
      at += first.length + 1;
      params.forEach(pair);
    }
    if (mark >= 0) {
      at = mark + 1;
      url.slice(at, end).split("&").forEach(pair);
    }
    if (hash >= 0) edits.push([hash, url.length, ""]);
    return edits;
  };
  const parts = urlParts(base => /^[a-z][a-z0-9+.-]*:\/\//i.exec(base)?.[0].length ?? -1);
  // The same as the broker reads it (redact_url).
  const brokerParts = urlParts(base => { const at = base.indexOf("://"); return at < 0 ? -1 : at + 3; });
  const run = (state, finders) => finders.reduce(edit, state);
  // Last, tokens with a provider's prefix and hex over 40 characters anywhere in it.
  const URL_RULES = [parts, prefixed, longHex];
  // A URL also loses what the rules before #13580's text patterns hide in the two layers together (see OLDER).
  const maskUrl = url => { url = String(url); return cover(run(unmasked(url), URL_RULES), run(unmasked(url), [parts, brokerParts, common])).out; };
  // Each URL that `re` finds in a text, by `rules`.
  const urls = (re, rules) => text => [...text.matchAll(re)].flatMap(({0:url, index}) =>
    changes(run(unmasked(url), rules), url.length).map(([from, to, instead]) => [index + from, index + to, instead]));
  const jwts = each(JWT);
  // One word after a credential scheme, `name=value` or a bracketed name. A value already masked is left alone, so
  //   `password=[REDACTED]` gains no stray `]` (R8).
  const credentials = text => [...text.matchAll(SCHEME)].map(m => [m.index + m[0].length - m[2].length, m.index + m[0].length]);
  // The same with every blank but the first, as the rule wrote it before.
  const schemes = text => [...text.matchAll(SCHEME)].map(m => [m.index + m[1].length + 1, m.index + m[0].length]);
  const words = re => text => [...text.matchAll(re)].map(m => [m.index + m[0].length - m[3].length, m.index + m[0].length, m])
    .filter(([from, , m]) => !text.startsWith(MASK, from) && masksText(decode(m[1]), m[3])).map(([from, to]) => [from, to]);
  const keyed = words(KEYED), bracketed = words(BRACKETED);
  // The values of secret names: those secret_text.js finds and those one-word rules, all in the same text, so that no
  //   finder hides a name from another. JWTs too, so that a value that starts with one is read to its end.
  const named = text => joined(text, [keyedSpans, jwts, credentials, keyed, bracketed].flatMap(find => find(text)));
  // The rules of secret_text.js around this file's own. Names come before shapes, since a shape can mask a part of a
  //   value and end it early.
  const RULES = [pem, urls(URL_IN_TEXT, URL_RULES), named, otherUrls, prefixed, coded, opaque, cards];
  // The value after a name and a separator, or after a credential scheme, as the broker's scrub_keyed reads one word.
  const BROKER_NAME = /[\w.-]+/g, BROKER_BRACKETS = /(?:(?:\[|%5b)[\w.-]*(?:\]|%5d)){1,4}/iy, BROKER_END = /[&;,"'}\] \n\r\t]/g;
  const BROKER_SEP = /["']?[\t\n\f\r ]*[:=][\t\n\f\r ]*["']?/y;
  function brokerWords(text) {
    const edits = [], after = (re, at) => { re.lastIndex = at; return re.test(text) ? re.lastIndex : -1; };
    let hit;
    BROKER_NAME.lastIndex = 0;
    while ((hit = BROKER_NAME.exec(text))) {
      let name = hit[0], end = BROKER_NAME.lastIndex;
      const whole = after(BROKER_BRACKETS, end);
      if (whole > end && after(BROKER_SEP, whole) >= 0) {
        const full = decode(text.slice(hit.index, whole));
        if (nameClass(full)) [name, end] = [full, whole];
      }
      BROKER_NAME.lastIndex = end;
      const scheme = /^(?:bearer|basic)$/i.test(name), from = scheme ? (text[end] === " " ? end + 1 : -1) : after(BROKER_SEP, end);
      if (from < 0 || !(scheme || nameClass(name))) continue;
      if (text.startsWith(MASK, from)) { BROKER_NAME.lastIndex = from + MASK.length; continue; }
      BROKER_END.lastIndex = from;
      const to = BROKER_END.exec(text)?.index ?? text.length;
      if (to > from && (scheme || masksText(name, text.slice(from, to)))) edits.push([from, to]);
      BROKER_NAME.lastIndex = to;
    }
    return edits;
  }
  // The rules of both layers before those patterns, in their order. They read the original text on their own, and
  //   scrubText hides what they hide too, so no mask of RULES changes what they find. The broker only adds masks.
  //   `BROKER` reads a URL to the characters Rust counts as white space.
  const BROKER_URL = /\b(?:https?|wss?):\/\/[^\t-\r \x85\xa0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000"'<>`\\]+/gi;
  const BROKER = [urls(BROKER_URL, [brokerParts]), jwts, brokerWords, common];
  const OLDER = [urls(URL_IN_TEXT, [parts]), jwts, schemes, keyed, bracketed, ...BROKER];
  const scrub = text => cover(run(unmasked(text), RULES), run(unmasked(text), OLDER));
  const scrubText = text => scrub(String(text)).out;
  // What the broker's older rules answer; the shared table holds both layers to it.
  const brokerText = text => run(unmasked(text), BROKER).out;
  // A text that only the broker masked before, which read its first `max` characters.
  const scrubField = (text, max = text.length) => cover(scrub(text), run(unmasked(text.slice(0, max)), BROKER)).out;
  const UUID = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
  function maskHeaders(headers, masks = none) {
    if (!headers || typeof headers !== "object") return null;
    const out = {};
    for (const [name, value] of Object.entries(headers)) {
      const text = masks.text(value); // #14102: before every other rule.
      out[masks.text(name)] = headerDenied(name) ? MASK : URL_HEADERS.includes(name.toLowerCase()) ? maskUrl(text) : scrubText(text);
    }
    return out;
  }
  const tooDeep = (v, depth) => depth > MAX_DEPTH ||
    (v !== null && typeof v === "object" && Object.values(v).some(x => tooDeep(x, depth + 1)));
  // Members of the objects in the JSON `text`, counted by the colons outside its strings.
  function members(text) {
    let n = 0;
    for (let i = 0; i < text.length; i++) {
      const c = text[i];
      if (c === ":") n++;
      else if (c === "\"") while (text[++i] !== "\"") if (text[i] === "\\") i++;
    }
    return n;
  }
  const membersOf = v => v === null || typeof v !== "object" ? 0
    : Object.values(v).reduce((n, x) => n + membersOf(x), Array.isArray(v) ? 0 : Object.keys(v).length);
  // Did parsing the valid JSON `text` to `parsed` drop a value? Of a repeated key only the last value is kept.
  const lossy = (text, parsed) => members(text) !== membersOf(parsed);
  // #13580 R3, R4, R6: secret-named values, a pair's value beside a secret name, the second of a [name, value]
  //   array, and secrets inside JSON strings are masked; `st.hits` counts them. GraphQL variables are no exception.
  //   #14496: `card` when `value` is a card object, a list of them, or JSON text of either; an object with a security code
  //   key of its own is one too, in any key order.
  function maskJson(value, depth, st, card = false) {
    if (Array.isArray(value)) {
      if (value.length === 2 && typeof value[0] === "string" && secretJson(value[0], value[1], card)) {
        st.hits += 1;
        return [value[0], MASK];
      }
      return value.map(v => maskJson(v, depth, st, card));
    }
    if (value && typeof value === "object") {
      const entries = Object.entries(value);
      card ||= entries.some(([k]) => CARD_CODES.includes(normalize(k)));
      const named = entries.find(([k, v]) => NAME_FIELDS.includes(k.toLowerCase()) && typeof v === "string" &&
        nameClass(v, card))?.[1];
      return Object.fromEntries(entries.map(([k, v]) => {
        const beside = named !== undefined && VALUE_FIELDS.includes(k.toLowerCase()) && secretJson(named, v, card);
        if (secretJson(k, v, card) || beside) { st.hits += 1; return [k, MASK]; }
        return [k, maskJson(v, depth, st, cardTail(k, CARD_HOLDS))];
      }));
    }
    if (typeof value !== "string") return value;
    if (depth > 0 && /^\s*[{[]/.test(value)) {
      let inner;
      try { inner = JSON.parse(value); } catch { inner = null; }
      if (inner !== null && typeof inner === "object" && !tooDeep(inner, 1)) {
        const sub = {hits:lossy(value, inner) ? 1 : 0}, out = maskJson(inner, depth - 1, sub, card);
        st.hits += sub.hits;
        return sub.hits > 0 ? JSON.stringify(out) : value;
      }
    }
    // A UUID alone is an ID (R6).
    const out = UUID.test(value) ? value : scrubText(value);
    if (out !== value) st.hits += 1;
    return out;
  }
  // #13580 R1: application/json or any */*+json, parameters allowed.
  function jsonMime(mime) {
    const [kind, sub, extra] = String(mime ?? "").split(";")[0].trim().toLowerCase().split("/");
    const tok = t => typeof t === "string" && /^[a-z0-9!#$&^_.+-]+$/.test(t);
    return extra === undefined && tok(kind) && tok(sub) &&
      ((kind === "application" && sub === "json") || (sub.length > 5 && sub.endsWith("+json")));
  }
  // #14102: `masks` hides the active header values first, in the parsed body. The text is
  //   kept as sent only when nothing was masked and parsing dropped nothing (a repeated key keeps its last value).
  // {body} redacted, or {skipped}: "not_json" (R1), "too_large" (R2 unscanned, or R5 after masking, never cut) or
  //   "unparsed" (#13580 S10: a JSON body that does not parse within MAX_DEPTH).
  function maskBody(text, mime, max = MAX_BODY, masks = none) {
    if (!jsonMime(mime)) return {skipped:"not_json"};
    text = String(text);
    if (bytes(text) > SCAN_CAP) return {skipped:"too_large"};
    const inner = text.replace(XSSI, "");
    if (inner.trim() === "") return {body:""};
    let parsed;
    try { parsed = JSON.parse(inner); } catch { return {skipped:"unparsed"}; }
    if (tooDeep(parsed, 1)) return {skipped:"unparsed"};
    const st = {hits:lossy(inner, parsed) ? 1 : 0};
    if (!masks.empty()) {
      parsed = masks.json(parsed, STRING_DEPTH, tooDeep, st);
      if (st.hits === 0 && masks.text(inner) !== inner) st.hits += 1;
    }
    const masked = maskJson(parsed, STRING_DEPTH, st);
    const out = st.hits === 0 ? inner : JSON.stringify(masked);
    return bytes(out) > max ? {skipped:"too_large"} : {body:out};
  }
  const within = (promise, ms) => Promise.race([promise, new Promise(done => setTimeout(done, ms))]);
  // #13580 C4: Chrome fires no onDetach when this extension detaches a tab itself (another command's claim clearing
  //   what it took for a leftover, an emulation reset), so a running capture watches our own detaches of its tab.
  //   #13580 fix3: the watch is put back to Chrome's own detach once no capture runs.
  //   #14546: a detach lets a held request go, so a reload not judged yet is stopped first.
  function watchDetach() {
    const api = chrome.debugger;
    if (api.detach?.netcapWatched) return;
    const real = api.detach;
    const watched = function (target, ...rest) {
      const mine = [...running].filter(run => run.tab === target?.tabId), leave = () => real.call(this, target, ...rest);
      const halts = mine.map(run => {
        run.lose();
        const halt = run.halt?.();
        return halt && Promise.race([halt, run.late]);
      }).filter(Boolean);
      if (halts.length === 0) return leave();
      const left = within(Promise.all(halts), 1000).then(leave);
      for (const run of mine) run.left = left.catch(() => {});
      return left;
    };
    Object.assign(watched, {netcapWatched:true, netcapReal:real});
    api.detach = watched;
  }
  function unwatchDetach() {
    const api = chrome.debugger;
    if (running.size === 0 && api.detach?.netcapWatched) api.detach = api.detach.netcapReal;
  }

  // One entry as the contract shapes it, from what the events recorded.
  // #14102: `masks` runs before maskUrl and maskHeaders, on every text the page or its server controls.
  function shaped(e, masks) {
    const mime = v => typeof v === "string" ? masks.text(v) : null, hide = v => typeof v === "string" ? scrubField(masks.text(v)) : null;
    return {target:e.target, method:e.method, url:maskUrl(masks.text(e.url)), resource_type:e.resource_type ?? null,
      status:e.status ?? null, status_text:hide(e.status_text), mime_type:mime(e.mime_type),
      request_headers:maskHeaders(e.request_headers, masks), response_headers:maskHeaders(e.response_headers, masks),
      request_body:e.request_body ?? null, response_body:e.response_body ?? null, body_skipped:e.body_skipped ?? null,
      body_truncated:Boolean(e.body_truncated), encoded_bytes:Number.isInteger(e.encoded_bytes) ? e.encoded_bytes : null,
      started_ms:Math.max(0, Math.round((e.started ?? 0) * 10) / 10),
      duration_ms:Number.isFinite(e.duration) ? Math.max(0, Math.round(e.duration * 10) / 10) : null,
      failed:e.failed ?? null};
  }
  // Why: the page's own traffic, as the page made it, with no request of ours (DOC-97 7.4).
  // What: see the file header. Returns {capture, entries, truncated}; the entries stay here for `fetch`.
  //   #13580 fix3: an exception no step named is BrowserDisconnected with reason `worker_exception` and the
  //   step it left in `site` (`netcapture.<step>`), never Chrome's text.
  // Test: tests/js/netcapture.test.mjs `a capture records the tab and a child iframe and detaches`,
  //   `the debugger is released on every exit path`, `a busy debugger is DebuggerBusy, not a hang`,
  //   `an unexpected exception in a read op names worker_exception and its site, never a bare BrowserDisconnected`,
  //   `a teardown command Chrome throws on synchronously still ends the tab's turn and removes the listeners`,
  //   `the detach watch is removed once no capture runs, after a refusal too`.
  // #14034: the class of an unexpected exception as a short token from a fixed list ("other" else), so a
  //   worker_exception reply says what kind of fault it was without relaying Chrome's text.
  // Test: tests/js/netcapture.test.mjs `a worker_exception reply names the exception class only`.
  const CLASSES = {Error:"error", TypeError:"type_error", RangeError:"range_error", ReferenceError:"reference_error",
    SyntaxError:"syntax_error", EvalError:"eval_error", URIError:"uri_error", AggregateError:"aggregate_error",
    DOMException:"dom_exception"};
  const exceptionClass = error => {
    const name = error !== null && typeof error === "object" ? error.name : undefined;
    return typeof name === "string" && Object.hasOwn(CLASSES, name) ? CLASSES[name] : "other";
  };
  async function capture(req, deps) {
    let step = "probe";
    try { return await record(req, deps, now => { step = now; }); } catch (error) {
      if (error?.fields) throw error;
      throw refuse("BrowserDisconnected", {tab:req.tab, reason:"worker_exception", site:`netcapture.${step}`,
        exception:exceptionClass(error)}); // #14034: the class token only, never the message.
    }
  }
  // Why: Chrome can leave every debugger command of a capture unanswered (a page script that never ends), and the
  //   tab's next command waits only TURN_WAIT for its turn (#12983).
  // What: a run is in `open` from before its turn until after it, so a stop finds it in every phase. `over` resolves
  //   at the stop, or when the attachment is lost, and ends each wait before the teardown; `late` resolves STOP_WAIT
  //   after the stop and ends every wait of the teardown together. Each command still goes out, in its order, before
  //   the turn is free. The stop of a load goes first, at the stop itself.
  // Test: tests/js/netcapture_stop.test.mjs; real Chromium in tests/extension/test_capture_stop_live.mjs.
  function opened(req) {
    let over, late;
    const run = {grant:req.grant, tab:req.tab, stopped:false, lost:false,
      over:new Promise(done => { over = done; }), late:new Promise(done => { late = done; }),
      lose() { run.lost = true; over(); },
      stop() {
        if (run.stopped) return;
        run.stopped = true;
        run.halt?.();
        over();
        setTimeout(late, STOP_WAIT);
      }};
    return run;
  }
  async function record(req, deps, at) {
    const run = opened(req);
    open.add(run);
    try { return await recorded(run, req, deps, at); } finally { open.delete(run); }
  }
  async function recorded(run, req, deps, at) {
    const changed = now => refuse("DocumentChanged", {tab:req.tab, access:now.access, document:now.document});
    const cancelled = () => refuse("BrowserDisconnected", {tab:req.tab, reason:"capture_cancelled", site:"netcapture.cancel"});
    // #12983: stopped before its turn, it ends at once and never asks for the debugger.
    const probe = async () => {
      const seen = await Promise.race([deps.probe(req.tab), run.over]);
      if (run.stopped || deps.stopped?.()) throw cancelled();
      return seen;
    };
    if (req.document === null) throw changed(await probe());
    const first = await probe();
    if (!first.access || first.document !== req.document) throw changed(first);
    if (req.include_bodies && req.url_filter === null) throw refuse("InvalidRequest");
    at("claim");
    let turn;
    try { turn = await deps.claim(req.tab, run.over); } catch (error) { throw run.stopped ? cancelled() : error; }
    if (run.stopped || deps.stopped?.()) { // #12983: stopped while it attached.
      await turn.release(turn.own);
      throw cancelled();
    }
    const masks = watch(); // #14102: this capture's header values, kept until it ends.
    const tabId = req.tab, sessions = new Map(), byKey = new Map(), early = new Map(), entries = [], pending = [];
    const state = {dropped:0, budget:0, base:null, last:Date.now(), loaded:false, detached:false, page:false,
      ended:false, closed:false};
    // #13580 C1: entries whose body read has not settled; past the wait each is marked, never left silently null.
    const reads = new Set();
    const unread = e => { e.body_skipped = "unavailable"; e.body_truncated = true; };
    // #13580 fix3: an argument Chrome's schema refuses throws before any Promise exists; as a rejection, every
    //   `.catch` and `quiet` below sees it, so teardown always reaches the turn's release.
    const cdp = (method, params = {}, sessionId) => {
      try {
        return chrome.debugger.sendCommand(sessionId ? {tabId, sessionId} : {tabId}, method, params);
      } catch (error) { return Promise.reject(error); }
    };
    // Why: the debugger's Page.reload sends a form again without asking (#14546; DOC-97 4.3), and only the reload's
    //   own request shows whether it would.
    // What: `arm` makes Chrome hold document requests, and bypasses the service worker, which would otherwise send
    //   the request out of sight. `gated` finds the reload's own request by its loader id, which Chrome names when
    //   the reload starts (Page.frameStartedNavigating), and judges only that one: a GET goes on and ends the hold;
    //   anything else, or a capture stopped by then, is aborted, which keeps the page. While the hold is on, no
    //   other request of the top frame but a GET goes on either, and none of them proves the reload safe. A
    //   beforeunload dialog is dismissed. `judged` waits for the verdict and throws ReloadRefused without a GET.
    //   `halt` stops the load; it runs before anything that lets a held request go without a GET verdict: `ungate`,
    //   the end of the wait, a stop of the capture, and our own detach of the tab (watchDetach). `undo` also answers a
    //   command of `arm` that Chrome finishes after the hold ended, unless a newer capture of the tab holds requests
    //   by then.
    //   Not covered: Chrome's own detach (the user cancels the debugging bar), which leaves nothing to stop with.
    // Test: tests/js/netcapture.test.mjs `a reload of a form result is refused and sends nothing`,
    //   `a reload whose request cannot be checked is refused as unconfirmed`,
    //   `a capture stopped while its reload is on the way sends no request`,
    //   `our own detach during a reload stops the load first`,
    //   `another request of the page is no proof that a reload is safe`,
    //   `header rules that end during a reload leave the bypass on until it is judged`,
    //   `a hold Chrome confirms too late is taken back`; real Chromium in tests/extension/test_capture_reload.mjs.
    const gate = {on:false, armed:false, sent:false, frame:null, loads:new Set(), verdict:null, answer:null, error:null,
      halted:null};
    run.gate = gate;
    run.halt = () => gate.sent && gate.verdict !== "get"
      ? gate.halted ??= cdp("Page.stopLoading").catch(() => {}) : null;
    // Each wait of the teardown; all of them end together STOP_WAIT after a stop.
    const bounded = (promise, ms) => Promise.race([within(promise, ms), run.late]);
    const unsafe = cause => refuse("ReloadRefused", {tab:tabId, cause, next:RELOAD_NEXT[cause]});
    const unhold = () => cdp("Fetch.disable").catch(() => {});
    // Active header rules (#14102) keep their own bypass.
    const unbypass = () => deps.headers(tabId) ? null : cdp("Network.setBypassServiceWorker", {bypass:false}).catch(() => {});
    function undo() {
      if ([...open].some(r => r !== run && r.tab === tabId && r.gate?.armed)) return;
      void unhold();
      void unbypass();
    }
    async function arm() {
      gate.on = gate.armed = true;
      const step = async (method, params) => {
        if (!gate.armed || run.stopped || run.lost) throw new Error("the capture is over");
        try { return await cdp(method, params); } finally { if (!gate.armed) undo(); }
      };
      const held = (async () => {
        gate.frame = (await step("Page.getFrameTree"))?.frameTree?.frame?.id;
        await step("Network.setBypassServiceWorker", {bypass:true});
        await step("Fetch.enable", {patterns:[{urlPattern:"*", resourceType:"Document", requestStage:"Request"}]});
        return typeof gate.frame === "string";
      })().catch(() => false);
      const sure = await Promise.race([within(held, GATE_WAIT), run.over]);
      if (!run.stopped && !run.lost && (sure !== true || gate.verdict)) throw unsafe("unconfirmed");
    }
    function gated(sid, method, p) {
      if (method === "Page.frameStartedNavigating") {
        if (gate.sent && p.frameId === gate.frame && /^reload/.test(p.navigationType)) gate.loads.add(p.loaderId);
      } else if (method === "Page.javascriptDialogOpening" && p.type === "beforeunload" && gate.sent && !gate.verdict) {
        gate.verdict = "unsaved_input";
        gate.answer = cdp("Page.handleJavaScriptDialog", {accept:false}, sid).catch(() => {});
      } else if (method === "Fetch.requestPaused") {
        const {requestId} = p, get = p.request?.method === "GET", own = gate.loads.has(p.networkId);
        const pass = own ? get && !run.stopped && !gate.verdict : get || p.frameId !== gate.frame;
        if (own) gate.verdict ??= pass ? "get" : "form_result";
        else if (!pass) gate.verdict ??= "unconfirmed";
        gate.answer = (pass ? cdp("Fetch.continueRequest", {requestId}, sid)
          : cdp("Fetch.failRequest", {requestId, errorReason:"Aborted"}, sid)).catch(() => {});
        // At once, so a form the reloaded page sends by itself is not held.
        if (gate.verdict === "get") { gate.on = false; gate.answer = unhold(); }
      }
    }
    async function ungate() {
      await bounded(run.halt(), 1000);
      if (gate.on) await bounded(unhold(), 1000);
      gate.on = gate.armed = false;
      await bounded(unbypass(), 1000);
    }
    async function judged() {
      const end = Date.now() + GATE_WAIT;
      let late = false; // A stopped capture listens on until then: the page may still ask before it is left.
      void run.late.then(() => { late = true; });
      while (!gate.verdict && !gate.error && !state.detached && !run.lost && !late && Date.now() < end) {
        await within(run.late, STEP);
      }
      if (state.detached || run.lost || late) return;
      if (gate.error && !gate.verdict) throw gate.error;
      if (!gate.verdict) {
        gate.verdict = "unconfirmed";
        gate.answer = run.halt();
      }
      await bounded(gate.answer, 1000);
      if (run.stopped || run.lost) return;
      if (gate.verdict !== "get") throw unsafe(gate.verdict);
      await ungate();
    }
    const filtered = url => req.url_filter !== null && !url.split(/[?#]/)[0].includes(req.url_filter);
    const since = t => (state.base === null ? 0 : (t - state.base) * 1000);
    // #14034: a filtered or over-cap request is stored as null; only a recorded entry can be in flight.
    const inFlight = () => [...byKey.values()].some(e => e !== null && typeof e === "object" && !e.done);
    function body(e, sid, requestId) {
      if (!req.include_bodies) { e.body_skipped = "not_requested"; return; }
      if (!jsonMime(e.mime_type)) { e.body_skipped = "not_json"; return; } // #13580 R1: nothing else is read.
      if (state.ended) { unread(e); return; } // #13580 C1: no read starts once the capture stopped recording.
      reads.add(e);
      pending.push(cdp("Network.getResponseBody", {requestId}, sid).then(got => {
        if (state.closed) return;
        reads.delete(e);
        if (got?.base64Encoded) { e.body_skipped = "binary"; return; }
        const out = maskBody(String(got?.body ?? ""), e.mime_type, req.max_body_bytes, masks);
        if (out.skipped) { e.body_skipped = out.skipped; e.body_truncated ||= out.skipped === "too_large"; return; }
        if (state.budget + out.body.length > BUDGET) { e.body_skipped = "budget"; e.body_truncated = true; return; }
        state.budget += out.body.length;
        e.response_body = out.body;
      }, () => { if (!state.closed) { reads.delete(e); e.body_skipped = "unavailable"; } }));
    }
    function start(sid, p) {
      const key = `${sid}|${p.requestId}`, request = p.request ?? {}, url = String(request.url ?? "");
      if (!WEB.test(url) || filtered(url)) { byKey.set(key, null); return; }
      if (entries.length >= MAX_ENTRIES) { state.dropped += 1; byKey.set(key, null); return; }
      if (state.base === null) state.base = p.timestamp;
      const e = {target:sid ? sessions.get(sid) ?? "iframe" : "tab", method:masks.text(request.method ?? "GET").toUpperCase().replace(/[^A-Z-]/g, "").slice(0, 16) || "GET",
        url, resource_type:p.type ?? null, request_headers:{...(request.headers ?? {}), ...(early.get(key) ?? {})},
        started:since(p.timestamp), t0:p.timestamp, done:false};
      early.delete(key);
      if (req.include_bodies && typeof request.postData === "string") {
        // #13580 R1: a request body follows the response rule: only JSON, by its Content-Type, is kept.
        const type = Object.entries(request.headers ?? {}).find(([k]) => k.toLowerCase() === "content-type")?.[1] ?? "";
        const out = maskBody(request.postData, type, req.max_body_bytes, masks);
        if (out.skipped) [e.body_skipped, e.body_truncated] = [out.skipped, out.skipped === "too_large"];
        else e.request_body = out.body;
      }
      entries.push(e);
      byKey.set(key, e);
    }
    function onEvent(source, method, p = {}) {
      if (source.tabId !== tabId) return;
      if (gate.on) gated(source.sessionId, method, p); // #14546: a stopped capture still aborts its reload.
      if (run.stopped) return;
      const sid = source.sessionId ?? "";
      if (method === "Target.attachedToTarget") {
        const kind = TARGETS[p.targetInfo?.type];
        if (!kind) { void cdp("Target.detachFromTarget", {sessionId:p.sessionId}, sid || undefined).catch(() => {}); return; }
        sessions.set(p.sessionId, kind);
        void cdp("Network.enable", {}, p.sessionId).catch(() => {});
        void cdp("Target.setAutoAttach", {autoAttach:true, waitForDebuggerOnStart:false, flatten:true}, p.sessionId)
          .catch(() => {});
        return;
      }
      if (method === "Target.detachedFromTarget") { sessions.delete(p.sessionId); return; }
      if (method === "Page.loadEventFired" && !sid) { state.loaded = true; return; }
      if (!method.startsWith("Network.")) return;
      state.last = Date.now();
      const key = `${sid}|${p.requestId}`, e = byKey.get(key);
      if (method === "Network.requestWillBeSent") {
        if (e && p.redirectResponse) {
          Object.assign(e, {status:p.redirectResponse.status, status_text:p.redirectResponse.statusText,
            response_headers:p.redirectResponse.headers, duration:(p.timestamp - e.t0) * 1000, done:true});
          byKey.delete(key);
        }
        start(sid, p);
      } else if (method === "Network.requestWillBeSentExtraInfo") {
        if (e) Object.assign(e.request_headers, p.headers ?? {});
        else if (e === undefined) early.set(key, p.headers ?? {});
      } else if (!e) {
        // Filtered, over the cap, or not seen starting: nothing to record.
      } else if (method === "Network.responseReceived") {
        const r = p.response ?? {};
        Object.assign(e, {status:r.status, status_text:r.statusText, mime_type:r.mimeType ?? null,
          resource_type:p.type ?? e.resource_type, response_headers:{...(r.headers ?? {}), ...(e.response_headers ?? {})}});
      } else if (method === "Network.responseReceivedExtraInfo") {
        e.response_headers = {...(e.response_headers ?? {}), ...(p.headers ?? {})};
      } else if (method === "Network.loadingFinished") {
        Object.assign(e, {encoded_bytes:p.encodedDataLength, duration:(p.timestamp - e.t0) * 1000, done:true});
        body(e, sid || undefined, p.requestId);
      } else if (method === "Network.loadingFailed") {
        Object.assign(e, {failed:scrubField(masks.text(p.errorText ?? "failed"), 128).slice(0, 128), duration:(p.timestamp - e.t0) * 1000,
          done:true});
      }
    }
    const onDetach = source => { if (source.tabId === tabId) state.detached = true; };
    const deadline = Date.now() + req.window_ms;
    try {
      // #13580 fix3: registered inside the try, so the finally below undoes each one on every exit path.
      running.add(run);
      watchDetach();
      chrome.debugger.onEvent.addListener(onEvent);
      chrome.debugger.onDetach.addListener(onDetach);
      // #12983: a stop ends the wait for each of these, and the ones after it are not sent.
      const step = async (name, send) => {
        if (run.stopped || run.lost) return;
        at(name);
        await Promise.race([send(), run.over]);
      };
      await step("enable", () => cdp("Network.enable", {}));
      await step("enable", () => within(deps.bypass(tabId).catch(() => {}), 1000)); // #14102: after every Network.enable.
      if (req.reload || req.until === "navigation") {
        await step("page_enable", () => { state.page = true; return cdp("Page.enable", {}); });
      }
      await step("auto_attach", () => cdp("Target.setAutoAttach", {autoAttach:true, waitForDebuggerOnStart:false, flatten:true}));
      if (req.reload) await step("arm", arm);
      if (req.reload && !run.stopped && !run.lost && !state.detached) { at("reload"); state.loaded = false; gate.sent = true; void cdp("Page.reload", {ignoreCache:false}).catch(e => { gate.error = e; }); }
      if (gate.sent) await judged(); // #14546: not the command's reply, which a dialog can hold.
      at("record");
      for (;;) {
        const now = Date.now();
        if (now >= deadline || run.stopped || state.detached || run.lost) break;
        if (req.until === "navigation" && state.loaded) break;
        if (req.until === "idle" && !inFlight() && now - state.last >= IDLE_MS) break;
        await within(run.over, STEP);
      }
      state.ended = true;
      at("bodies");
      await Promise.race([within(Promise.allSettled(pending), BODY_WAIT), run.over]);
      state.closed = true;
      for (const e of reads) unread(e);
    } finally {
      state.ended = state.closed = true;
      // #13580 fix3: the turn ends even when a teardown step throws, or every later command on the tab waits on it.
      try {
        chrome.debugger.onEvent.removeListener(onEvent);
        chrome.debugger.onDetach.removeListener(onDetach);
        running.delete(run);
        unwatchDetach();
        // #13580 C4: an attachment another command replaced is not ours to tear down or detach.
        if (!state.detached && !run.lost) {
          const quiet = p => bounded(p.catch(() => {}), 1000);
          await Promise.all([...sessions.keys()].map(async sessionId => {
            await quiet(cdp("Network.disable", {}, sessionId));
            await quiet(cdp("Target.detachFromTarget", {sessionId}));
          }));
          if (gate.armed) await ungate(); // #14546
          await quiet(cdp("Target.setAutoAttach", {autoAttach:false, waitForDebuggerOnStart:false, flatten:true}));
          // #14102: active header rules keep Network on, and their service-worker bypass with it.
          if (!deps.headers(tabId)) await quiet(cdp("Network.disable", {}));
          await quiet(deps.bypass(tabId));
          if (state.page) await quiet(cdp("Page.disable", {}));
        }
      } catch (error) { at("teardown"); throw error; } finally {
        gate.on = gate.armed = false;
        await within(run.left, 1500); // #14546: the turn's next user attaches after this detach, not before it.
        masks.end(); // #14102: no later value; the ones seen still mask the entries below.
        await turn.release(turn.own && !run.lost);
      }
    }
    if (state.detached) throw refuse("BrowserDisconnected", {tab:tabId, reason:"debugger_detached", site:"netcapture.detach"});
    if (run.lost) throw refuse("BrowserDisconnected", {tab:tabId, reason:"debugger_lost", site:"netcapture.lost"});
    if (run.stopped) throw cancelled();
    at("shape");
    const out = entries.map(e => shaped(e, masks));
    const id = handle();
    if (out.length > 0) {
      held.set(id, {grant:req.grant, tab:tabId, entries:out, timer:setTimeout(() => held.delete(id), KEEP_MS)});
    }
    return {capture:id, entries:out.length, truncated:state.dropped > 0 || out.some(e => e.body_truncated)};
  }

  // Hands over the entries from `from` in one batch of at most BATCH frame bytes; the last batch frees the buffer.
  //   #13580 R5: an entry over BATCH alone goes as `part` slices of its JSON text, PART units each, from `offset`;
  //   `next` moves past it with the last slice.
  // Test: tests/js/netcapture.test.mjs `batches stay under the native frame and free the buffer`,
  //   `R5: a 2 MiB entry crosses the 1 MiB frame in parts`.
  function fetch(req) {
    const kept = held.get(req.capture);
    if (!kept || kept.grant !== req.grant || kept.tab !== req.tab || req.from >= kept.entries.length) {
      throw refuse("InvalidRequest");
    }
    const done = next => {
      if (next >= kept.entries.length) { clearTimeout(kept.timer); held.delete(req.capture); }
    };
    if (kept.text?.from !== req.from) kept.text = {from:req.from, json:JSON.stringify(kept.entries[req.from])};
    const json = kept.text.json;
    if (req.offset > 0 || wire(json) + 2 > BATCH) {
      if (req.offset >= json.length) throw refuse("InvalidRequest");
      let end = Math.min(json.length, req.offset + PART);
      if (end < json.length && /[\uD800-\uDBFF]/.test(json[end - 1])) end -= 1; // never split a surrogate pair
      const next = end === json.length ? req.from + 1 : req.from;
      done(next);
      return {entries:[], next, part:json.slice(req.offset, end), part_end:end, part_total:json.length};
    }
    const batch = [];
    let size = 2;
    for (let i = req.from; i < kept.entries.length; i++) {
      const next = wire(JSON.stringify(kept.entries[i])) + 1;
      if (batch.length > 0 && size + next > BATCH) break;
      batch.push(kept.entries[i]);
      size += next;
    }
    const next = req.from + batch.length;
    done(next);
    return {entries:batch, next};
  }

  function drop(keep) {
    for (const run of open) if (keep(run)) run.stop();
    for (const [id, kept] of held) if (keep(kept)) { clearTimeout(kept.timer); held.delete(id); }
  }
  return {
    spec, fetchSpec, capture, fetch, maskUrl, maskHeaders, maskBody, headerDenied, nameClass, jsonMime, scrubText, brokerText,
    exceptionClass, // #14034: pages.js names a read op's worker_exception class with it.
    // #13580: a capture, and any buffer it left, ends with its grant and with the native link (worker.js).
    async cancelGrant(grant) { drop(r => r.grant === grant); },
    async cancelAll() { drop(() => true); },
    async cancelTab(tab) { drop(r => r.tab === tab); }, // #12983: the user's Cancel.
  };
})();
