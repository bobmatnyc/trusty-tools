// What a console read hides in page text (#11213, controls 2, 3, 6 and 7; DOC-97 4.8).
// Why: the console holds text the page never shows, written by code that logs tokens and by hostile pages. The rules
//   of netcapture.js were built for headers, URLs and JSON, not for sentences.
// What: `clean` answers {text, cut}, or null for raw text over MAX_RAW, which the caller counts. In order: active
//   header values, control and invisible characters removed (`strip`), header values again, PEM private keys, URLs
//   (`webUrl`; escaped and percent-encoded ones too, `maskEveryUrl`), IDs in other paths, JWTs, provider prefixes, named secrets (`keyed`), card numbers, opaque tokens, then the cut.
//   `cleanUrl` reduces a field that is one URL. src/console_text.rs applies the same rules again in the broker; one
//   table, tests/fixtures/console_text.json, drives the tests of both. page_capture_network does not use this file.
//   Masking cannot find every secret, so the answer stays untrusted page text. Every scan is linear, since the page
//   controls the text.
// Needs header_masks.js and netcapture.js (nameClass). Top-level code touches no `chrome` API.
// Test: tests/js/console_text.test.mjs.
globalThis.TrustyConsoleText = (() => {
  const MASK = "[REDACTED]", MAX_RAW = 64 * 1024, MAX_TEXT = 2048;
  const {nameClass} = globalThis.TrustyNetCapture;
  const encoder = new TextEncoder();

  // Colour and cursor codes, terminal strings (to their end or the end of the line), other escapes.
  const ANSI = new RegExp("(?:\\x1b\\[|\\x9b)[0-?]*[ -/]*[@-~]?" +
    "|(?:\\x1b[\\]PX^_]|[\\x90\\x98\\x9d-\\x9f])[^\\x07\\x1b\\x9c\\r\\n]*(?:\\x07|\\x1b\\\\|\\x9c)?|\\x1b[ -/]*[0-~]?", "g");
  const BREAK = new RegExp("\\r\\n?|[\\x85\\u2028\\u2029]", "g");
  // Control, zero-width, bidirectional and other characters that draw nothing, and half surrogate pairs.
  const HIDDEN = new RegExp("[\\0-\\x08\\x0b-\\x1f\\x7f-\\x9f\\xad\\u034f\\u061c\\u115f\\u1160\\u17b4\\u17b5\\u180b-\\u180f" +
    "\\u200b-\\u200f\\u202a-\\u202e\\u2060-\\u206f\\u3164\\ufe00-\\ufe0f\\ufeff\\uffa0\\ufff0-\\ufffb\\p{Surrogate}" +
    "\\u{1d173}-\\u{1d17a}\\u{e0000}-\\u{e0fff}]", "gu");
  const strip = text => text.replace(ANSI, "").replace(BREAK, "\n").replace(HIDDEN, "");

  // Where the first character of the class `re` (sticky-free, global) sits from `at` on, else the length.
  function find(re, text, at) {
    re.lastIndex = at;
    return re.exec(text)?.index ?? text.length;
  }
  function maskPem(text) {
    const BEGIN = "-----BEGIN ", END = "-----END ", RULE = "-----";
    let out = "", copied = 0, at = 0;
    while ((at = text.indexOf(BEGIN, at)) >= 0) {
      const label = text.slice(at + BEGIN.length, at + 80), shut = label.indexOf(RULE);
      if (shut < 0 || !label.slice(0, shut).includes("PRIVATE KEY")) { at += BEGIN.length; continue; }
      const last = text.indexOf(END, at), rule = last < 0 ? -1 : text.indexOf(RULE, last + END.length);
      out += text.slice(copied, at) + MASK;
      copied = at = rule < 0 ? text.length : rule + RULE.length;
    }
    return out + text.slice(copied);
  }

  // Where the punctuation that closes a sentence or a bracket after a URL starts; with `lines`, a `:line:column`
  //   before it too. A mask's own bracket stays with the mask.
  function tailStart(text, lines) {
    const digit = i => text[i] >= "0" && text[i] <= "9";
    let end = text.length;
    while (end > 0 && ")]},;.!:'\\".includes(text[end - 1])) end--;
    if (text[end] === "]" && text.startsWith(MASK, end + 1 - MASK.length)) end++;
    if (!lines) return end;
    let at = end;
    for (let group = 0; group < 2; group++) {
      let from = at;
      while (at - from < 7 && digit(from - 1)) from--;
      if (from === at || text[from - 1] !== ":") return end;
      at = from - 1;
    }
    return at;
  }
  const opaque = s => s.length >= 20 && /[0-9]/.test(s);
  // Each ID-like part as `:id`: a whole segment by DOC-97 4.8, a part of one only with a digit, so a file name stays
  //   readable.
  const ids = s => /^[0-9]+$/.test(s) || (/^[\w-]{20,}$/.test(s) && /[0-9A-Z]/.test(s)) ||
    /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(s) ? ":id" : s.replace(/[\w-]+/g, p => opaque(p) ? ":id" : p);
  // One segment of a URL's path: a path parameter goes, and `name=value` keeps the name.
  function segment(raw) {
    const text = raw.split(";", 1)[0];
    if (text.includes("%")) {
      const plain = text.replace(/%([0-9a-f]{2})/gi, (_, h) => String.fromCharCode(parseInt(h, 16)));
      if (/[?#=&;@]/.test(plain) || ids(plain) !== plain) return ":id";
    }
    const eq = text.indexOf("=");
    return eq < 0 || eq === text.length - 1 ? ids(text) : `${ids(text.slice(0, eq))}=${MASK}`;
  }
  const HOST = /^(?:[A-Za-z0-9_.\x80-\u{10ffff}-]+|\[[0-9a-f:.]+\])(?::[0-9]{1,5})?$/iu;
  // Origin and path of `open` + `rest`, which holds no query or fragment; `open` (`https://`, `//`) alone when the host
  //   is no host.
  function webUrl(open, rest) {
    const [authority, ...path] = rest.split("/"), host = authority.slice(authority.lastIndexOf("@") + 1);
    return HOST.test(host) ? [open + host, ...path.map(segment)].join("/") : open;
  }
  const WEB = ["http", "https", "ws", "wss"];
  const URL_END = /[\s"<>`]/g, PATH_END = /[\s"<>`?#'\\]/g;
  // Every `scheme://` URL, and `//host/path` where no path goes on before it.
  function maskUrls(text) {
    let out = "", copied = 0, at = 0;
    while ((at = text.indexOf("//", at)) >= 0) {
      let start = at, scheme = "";
      const rest = at + 2;
      if (at > copied && text[at - 1] === ":") {
        while (start - 1 > copied && /[A-Za-z0-9+.-]/.test(text[start - 2])) start--;
        while (start < at && !/[A-Za-z]/.test(text[start - 1])) start++;
        if (start < at) scheme = text.slice(--start, at - 1); else start = at;
      }
      const bare = scheme === "", web = bare || WEB.includes(scheme.toLowerCase());
      at = rest;
      if (bare && (/[\w.~%/-]/.test(text[start - 1] ?? "") || find(PATH_END, text, rest) === rest)) continue;
      out += text.slice(copied, start);
      if (!web) {
        const end = find(URL_END, text, rest);
        copied = rest + tailStart(text.slice(rest, end), false);
        out += `${scheme}://`;
      } else {
        const path = find(PATH_END, text, rest);
        const query = text[path] === "?" || text[path] === "#";
        const head = text.slice(rest, path), stop = query ? head.length : tailStart(head, true);
        out += webUrl(bare ? "//" : `${scheme.toLowerCase()}://`, head.slice(0, stop));
        copied = query ? path + tailStart(text.slice(path, find(URL_END, text, path)), true) : rest + stop;
      }
      at = Math.max(rest, copied);
    }
    return out + text.slice(copied);
  }
  // `%XX` of a printable character as itself; without `all`, not of one that would end a URL, nor of `%`, whose next
  //   layer would then be undone with this one.
  const decoded = (text, all) => text.replace(/%([2-7][0-9a-f])/gi, (as, h) => {
    const c = String.fromCharCode(parseInt(h, 16));
    return c === "\x7f" || (!all && /[\s"'<>`\\%]/.test(c)) ? as : c;
  });
  // A slash as JSON may write it (`\/`, `\u002f`, in a string of a string too).
  const slashes = text => text.replace(/(?<!\\)\\+(?:\/|u002f)/gi, "/");
  // Why: a URL inside JSON or inside another URL is escaped or percent-encoded, and `name%3Dvalue` holds a value too
  //   (#11213 S1). What: one layer is undone at a time. Before each step the URLs are reduced, relative queries dropped
  //   and named values masked, since a `%2F` of a password is no slash, and a decoded space, quote or `&` would end a
  //   value early (D1). A text comes out decoded.
  function maskEveryUrl(text) {
    const hide = t => maskKeyed(dropQueries(maskUrls(t)));
    let now = text.replace(/%(?:25){4,}/g, "%252525");
    for (let layer = 0; layer < 8; layer++) {
      const next = decoded(hide(decoded(hide(slashes(now)), false)), true);
      if (next === now) return now;
      now = next;
    }
    return hide(slashes(now));
  }
  // The query of a URL without a scheme (`GET /join?invite=x`).
  function dropQueries(text) {
    const QUERY = /(?<=[\w/.])\?[\w.%[\]-]{1,64}=/g;
    let out = "", copied = 0, hit;
    while ((hit = QUERY.exec(text))) {
      out += text.slice(copied, hit.index);
      const end = find(URL_END, text, hit.index);
      copied = QUERY.lastIndex = Math.max(hit.index + 1, hit.index + tailStart(text.slice(hit.index, end), true));
    }
    return out + text.slice(copied);
  }

  const cased = s => /[A-Z]/.test(s) && /[a-z]/.test(s);
  // The ID-like segments of a path without a scheme and a host (#11213 S1). `2026/12/28` and `3/4` stay. Base64 may
  //   hold a slash: a run that looks like it is left whole for maskOpaque, which must see all of it.
  function maskPaths(text) {
    return text.replace(/(?:https?|wss?):\/\/[^\s"'<>`\\]*|[\w.~@:+*!$%/-]+/g, all => {
      if (!all.includes("/") || /^(?:https?|wss?):\/\//.test(all)) return all;
      const end = tailStart(all, true), head = all.slice(0, end), parts = head.split("/");
      if (parts.every(p => /^[0-9]*$/.test(p)) && parts[0] !== "") return all;
      const kept = [], out = parts.map((p, i) => {
        const colon = p.indexOf(":"), user = colon > 0 && p.lastIndexOf("@") > colon;
        const id = user ? ":id" : i === 0 && /^[0-9]+$/.test(p) ? p : ids(p);
        if (id === p) kept.push(p);
        return id;
      });
      const coded = head.length >= 32 && /^[A-Za-z0-9+/]+$/.test(head) && cased(head) &&
        kept.some(p => !/^v[0-9]+$/.test(p) && /[0-9+]|[a-z][A-Z]|[A-Z]{2}/.test(p));
      return coded ? all : out.join("/") + all.slice(end);
    });
  }

  const JWT = /(?<![\w-])eyJ[\w-]{5,}\.[\w-]{5,}(?:\.[\w-]*)?/g;
  // The first six by control 7, with a body of 12 that is not a plain name (`npm_config_registry`); then those of
  //   trusty-common's secret_scrub.rs, by its length.
  const PREFIX = new RegExp("(?<![A-Za-z0-9])(?:(sk_live_|AIza|ya29\\.|npm_|SG\\.|hvs\\.)" +
    "|gh[pousr]_|github_pat_|glpat-|sk-|xox[abp]-|AKIA|ASIA)", "g");
  const BODY_END = /[^\w.-]/g;
  function maskPrefixed(text) {
    let out = "", copied = 0, hit;
    PREFIX.lastIndex = 0;
    while ((hit = PREFIX.exec(text))) {
      const start = hit.index, from = start + hit[0].length;
      let end = find(BODY_END, text, from);
      const cut = text[end] === "\u2026" && end - from >= 4; // Chrome shortened it.
      while (end > from && text[end - 1] === ".") end--;
      const long = hit[1] ? end - from >= 12 : end - start >= 20;
      if (cut || (long && (!hit[1] || /[0-9A-Z]/.test(text.slice(from, end))))) {
        out += text.slice(copied, start) + MASK;
        copied = PREFIX.lastIndex = end;
      } else if (long) PREFIX.lastIndex = end; // Read once: a run of `npm_` stays linear.
      else PREFIX.lastIndex = from;
    }
    return out + text.slice(copied);
  }
  const NAME = /[\w.-]+/g, SPACES = /[^\s]/g, SPACE = /\s/g, BLANKS = /[^ \t]/g, LINE = /\n/g;
  const LIST_END = /[,}\]\n]/g, WORD_END = /[&;,"'}\]\s]/g, TOKEN_END = /[\s"'<>`,;)}\]]/g, LINK_END = /[\s"'<>`\\]/g;
  const SOURCE = /\.(?:[cm]?[jt]s|[jt]sx|vue|svelte|html?|css|json|php|py|rb|go|rs|java)$/i;
  const PLACE = /[0-9]{1,7}(?![A-Za-z0-9_])/y;
  const plain = v => /^[A-Za-z0-9_.-]{1,15}$/.test(v) && /[A-Za-z]/.test(v);
  // Backslashes (JSON inside a string) and a quote at `at`: {depth, mark, from}, or null.
  function quoteAt(text, at) {
    let depth = 0;
    while (depth < 16 && text[at + depth] === "\\") depth++;
    const mark = text[at + depth];
    return mark === "\"" || mark === "'" ? {depth, mark, from:at + depth + 1} : null;
  }
  // Where a quoted value ends: at the same quote with no more backslashes than opened it, or at the line's end.
  function quoteEnd(text, {depth, mark, from}) {
    let slashes = 0;
    for (let i = from; i < text.length; i++) {
      const c = text[i];
      if (c === "\n") return i;
      if (c === mark && (slashes <= depth || (depth === 0 && slashes % 2 === 0))) return i - Math.min(slashes, depth);
      slashes = c === "\\" ? slashes + 1 : 0;
    }
    return text.length;
  }
  // The value after `Basic`: `basic authentication` is prose.
  const holds = value => !value.startsWith("(") && !value.includes("://") && ((value.length >= 4 &&
    /[0-9]/.test(value)) || (value.length >= 8 && /[a-z]/.test(value) && /[A-Z]/.test(value.slice(1))));
  // At most three characters, none a letter or digit, as in `Unexpected token <`.
  const marks = word => word.length <= 6 && [...word].length <= 3 && !/[\p{Alphabetic}\p{N}]/u.test(word);
  // Is it the `(place)` of a stack frame, after a function with a secret name?
  function inFrame(word) {
    const place = word.startsWith("(") && word.endsWith(")") ? word.slice(1, -1) : "";
    return ["<anonymous>", "native"].includes(place) || place.endsWith("://") || /:[0-9]{1,7}:[0-9]{1,7}$/.test(place);
  }
  // The value of the secret name text[start, end): [from, to] to mask, or [to, to] to go on at `to`.
  // `name: value` and `name=value` are masked to the closing quote or the line's end, since a value may hold spaces;
  //   a weak name (key, code, access) only over one word that is not plain nor a short number.
  function valueOf(text, start, end) {
    const name = text.slice(start, end), scheme = /^(?:bearer|basic)$/i.test(name), none = [end, end];
    const strength = scheme ? "strong" : nameClass(name);
    if (!strength) return none;
    const strong = strength === "strong", source = SOURCE.test(name);
    let at = end;
    for (let i = 0; i < 4; i++) at += text[at] === "]" ? 1 : /^%5d$/i.test(text.slice(at, at + 3)) ? 3 : 0;
    const shut = quoteAt(text, at), mark = find(SPACES, text, shut ? shut.from : at), sep = text[mark];
    if (sep === ":" || sep === "=" || (sep === "," && shut && strong)) {
      PLACE.lastIndex = mark + 1;
      if (sep === ":" && (/(?:Error|Exception|Warning)$/.test(name) || (source && PLACE.test(text)))) return none;
      const value = find(SPACES, text, mark + 1), open = quoteAt(text, value);
      const from = open ? open.from : value;
      if (strong) {
        if (open) return [from, quoteEnd(text, open)];
        if (shut && text.startsWith(MASK, from)) return [from, from + MASK.length];
        return [from, find(shut ? LIST_END : LINE, text, from)];
      }
      if (text.startsWith(MASK, from)) return [from + MASK.length, from + MASK.length];
      const to = open ? quoteEnd(text, open) : find(WORD_END, text, from), word = text.slice(from, to).replace(/\)$/, "");
      return plain(word) || /^[0-9]{0,4}$/.test(word) || word.includes("://") ? [to, to] : [from, to];
    }
    return spaced(text, shut ? shut.from : end, {strong, scheme:scheme && name.toLowerCase(), source}, none);
  }
  // The same for a name and a space alone (#11213 F3). Two logged values are joined by one space and look like prose,
  //   so a strong name masks to the closing quote or the line's end, prose too; `Bearer` only the next word.
  function spaced(text, at, {strong, scheme, source}, none) {
    if (source || !/[ \t]/.test(text[at] ?? "")) return none;
    const value = find(BLANKS, text, at), open = quoteAt(text, value), masked = value + MASK.length;
    if (open) {
      const to = quoteEnd(text, open);
      const inner = text.slice(open.from, to);
      return strong && !marks(inner) && (scheme !== "basic" || holds(inner)) ? [open.from, to] : none;
    }
    if (text.startsWith(MASK, value) && (scheme || !strong)) return [masked, masked];
    const word = text.slice(value, find(SPACE, text, value)), token = text.slice(value, find(TOKEN_END, text, value));
    if (word === "" || marks(word) || word.includes("://") || inFrame(word)) return none;
    if (scheme) return scheme === "bearer" || holds(token) ? [value, value + token.length] : none;
    if (strong) return [value, find(LINE, text, value)];
    return token === "" || /^[([]/.test(token) || plain(token) || /^[0-9]{0,4}$/.test(token) || marks(token) ? none
      : [value, value + token.length];
  }
  function maskKeyed(text) {
    let out = "", copied = 0, hit;
    NAME.lastIndex = 0;
    while ((hit = NAME.exec(text))) {
      const end = NAME.lastIndex;
      if (text.startsWith("://", end)) { NAME.lastIndex = find(LINK_END, text, end); continue; } // Reduced already.
      const [from, to] = valueOf(text, hit.index, end);
      if (to > from) {
        out += text.slice(copied, from) + MASK;
        copied = to;
      }
      NAME.lastIndex = Math.max(end, to);
    }
    return out + text.slice(copied);
  }

  // Card numbers: 13 to 19 digits in groups split by one space or hyphen, with a card's first digit and check digit.
  function isCard(digits) {
    const n = digits.length, lead = digits[0];
    if (!(n === 13 ? lead === "4" : n === 14 || n === 15 ? lead === "3" : n === 16 ? lead >= "2" && lead <= "6"
      : lead >= "4" && lead <= "6")) return false;
    const sum = [...digits].reverse().reduce((s, c, i) => s + (i % 2 ? (c * 2 > 9 ? c * 2 - 9 : c * 2) : +c), 0);
    return sum % 10 === 0;
  }
  function maskCards(text) {
    const GROUP = /[0-9]+/g;
    let out = "", copied = 0, hit;
    while ((hit = GROUP.exec(text))) {
      const start = hit.index;
      let end = GROUP.lastIndex, digits = hit[0], card = -1;
      if (/^[0-9]\.$/.test(text.slice(Math.max(0, start - 2), start))) continue; // The decimals of a number.
      while (digits.length <= 19) {
        if (digits.length >= 13 && isCard(digits)) card = end;
        const more = /^[ -]([0-9]{1,19})(?![0-9])/.exec(text.slice(end, end + 21));
        if (!more) break;
        digits += more[1];
        end += more[0].length;
      }
      if (card < 0) continue;
      out += text.slice(copied, start) + MASK;
      copied = GROUP.lastIndex = card;
    }
    return out + text.slice(copied);
  }

  const mixed = s => /[0-9]/.test(s) && cased(s);
  const UUID = /(?<![A-Za-z0-9])[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}(?![A-Za-z0-9])/gi;
  const BASE64 = /([A-Za-z0-9+/]+)(={0,2})/g;
  // Unnamed tokens, by length and form; Chrome shortens a text with "…", so a part beside it may be shorter.
  function maskOpaque(text) {
    const least = (whole, at, end) => whole[at - 1] === "\u2026" || whole[end] === "\u2026" ? 16 : 32;
    // Base64, with a slash too. A URL is reduced already, so in one only `+` or padding tells base64 from a path.
    const coded = (all, body, pad, at, whole, url) => body.length >= least(whole, at, at + all.length) &&
      ((pad || body.includes("+")) ? mixed(body) || (!url && cased(body)) : !url && body.includes("/") && cased(body)) ? MASK : all;
    text = text.replace(/(?:https?|wss?):\/\/[^\s"'<>`\\]*|([A-Za-z0-9+/]+)(={0,2})/g, (all, body, pad, at, whole) =>
      body === undefined ? all.replace(BASE64, (...m) => coded(...m, true)) : coded(all, body, pad, at, whole, false));
    return text.replace(/[\w-]+/g, (all, at, whole) => {
      const min = least(whole, at, at + all.length);
      if (all.length < min) return all;
      const parts = all.replace(UUID, MASK).replace(/[A-Za-z0-9]+/g, p => p.length >= min &&
        (/^[0-9a-f]+$/i.test(p) || (/[0-9]/.test(p) && /[A-Za-z]/.test(p)) || cased(p)) ? MASK : p);
      return parts === all && cased(all) ? MASK : parts;
    });
  }

  // The first `limit` UTF-8 bytes: no character and no mask in two.
  function cutTo(text, limit) {
    if (text.length * 3 <= limit) return {text, cut:false};
    const {read} = encoder.encodeInto(text, new Uint8Array(limit));
    if (read === text.length) return {text, cut:false};
    const mask = text.lastIndexOf(MASK, read - 1);
    return {text:text.slice(0, mask >= 0 && mask + MASK.length > read ? mask : read), cut:true};
  }
  const tooLong = raw => raw.length > MAX_RAW || encoder.encode(raw).length > MAX_RAW;
  // Header values first, since a later rule can cut one; again after `strip`, which can join a split one.
  const opened = (raw, masks) => masks.text(strip(masks.text(raw)));
  function clean(raw, limit, masks) {
    const text = String(raw);
    if (tooLong(text)) return null;
    const passes = [maskPem, maskEveryUrl, dropQueries, maskPaths, t => t.replace(JWT, MASK), maskPrefixed, maskKeyed, maskCards, maskOpaque];
    return cutTo(passes.reduce((t, pass) => pass(t), opened(text, masks)), limit);
  }
  // A field that is one URL: origin and path for the web, else the scheme; "" for anything else, null past MAX_RAW.
  function cleanUrl(raw, masks) {
    if (tooLong(String(raw))) return null;
    const m = /^([a-z][a-z0-9+.-]*):(\/\/)?([^?#]*)/i.exec(opened(String(raw), masks));
    if (!m) return "";
    const scheme = m[1].toLowerCase();
    return m[2] && WEB.includes(scheme) ? webUrl(`${scheme}://`, m[3]) : `${scheme}:${m[2] ?? ""}`;
  }
  return {MAX_RAW, MAX_TEXT, clean, cleanUrl};
})();
