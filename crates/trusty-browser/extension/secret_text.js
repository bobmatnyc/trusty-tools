// The secret shapes masked in free text (#13580; DOC-97 4.8.1).
// Why: a sentence, a log line or a JSON string holds a secret without the name or the place the rules for headers,
//   URLs and JSON look for. What: each finder answers the edits of one shape in its text, `[from, to]` for
//   `[REDACTED]` or `[from, to, instead]`, in order and apart: `pem` PEM private keys, `otherUrls` what follows a scheme
//   other than http(s) and ws(s), `prefixed` tokens with a provider's prefix, `cards` payment card numbers, `coded` and
//   `opaque` unnamed tokens, `longHex` hex over 40, `common` the rules of trusty-common's scrub_secret_like.
//   `keyedSpans` finds the values of secret names (netcapture.js nameClass), to the end of the line, the quote or the
//   form pair; `joined` makes edits of spans that can overlap. `edit` applies edits, and `cover` hides in one result
//   what another hides too.
//   src/secret_names.rs, src/secret_text.rs and src/secret_edits.rs mirror these; one table,
//   tests/fixtures/secret_text.json, drives the tests of both.
//   Unnamed secrets and personal data can still pass. A page writes this text, so every scan is linear.
// Needs netcapture.js (nameClass) when it runs, not when it loads. Top-level code touches no `chrome` API.
// Test: tests/js/secret_text.test.mjs.
globalThis.TrustySecretText = (() => {
  const MASK = "[REDACTED]";
  // Longest run of letters alone that is read as a token.
  const MAX_LETTERS = 4096;

  // Where the first character of the class `re` (sticky-free, global) sits from `at` on, else the length.
  function find(re, text, at) {
    re.lastIndex = at;
    return re.exec(text)?.index ?? text.length;
  }
  // A text and its result so far: `out`, and `runs` of [at in out, at in the text, length], the parts still as sent.
  const unmasked = text => ({out:text, runs:[[0, 0, text.length]]});
  // `state` with the edits that `find` answers for its `out`.
  function edit(state, find) {
    const edits = find(state.out);
    if (edits.length === 0) return state;
    const runs = [];
    let out = "", at = 0, r = 0;
    function keep(to) {
      while (r < state.runs.length && state.runs[r][0] < to) {
        const [here, sent, size] = state.runs[r], from = Math.max(here, at), end = Math.min(here + size, to);
        if (end > from) runs.push([out.length + from - at, sent + from - here, end - from]);
        if (here + size > to) break;
        r++;
      }
      out += state.out.slice(at, to);
    }
    for (const [from, to, instead = MASK] of edits) {
      keep(from);
      out += instead;
      at = to;
    }
    keep(state.out.length);
    return {out, runs};
  }
  // What `state` changed in its text, as edits of that text.
  function changes(state, length) {
    const edits = [];
    let sent = 0, at = 0;
    for (const [here, from, size] of [...state.runs, [state.out.length, length, 0]]) {
      if (from > sent) edits.push([sent, from, state.out.slice(at, here)]);
      [sent, at] = [from + size, here + size];
    }
    return edits;
  }
  // `shown` with every character masked that `older`, a result of the same text, does not show; blanks and masks alone stay.
  function cover(shown, older) {
    return edit(shown, out => {
      const edits = [];
      let o = 0;
      const beside = (from, to) => out.startsWith(MASK, from - MASK.length) || out.startsWith(MASK, to) ? "" : MASK;
      for (const [here, sent, size] of shown.runs) {
        let at = sent;
        const hide = to => {
          const start = here + at - sent, end = here + to - sent;
          if (to > at && out.slice(start, end).replaceAll(MASK, "").trim() !== "") edits.push([start, end, beside(start, end)]);
        };
        while (o < older.runs.length && older.runs[o][1] < sent + size) {
          const [, from, length] = older.runs[o];
          hide(Math.min(from, sent + size));
          at = Math.max(at, from + length);
          if (at >= sent + size) break;
          o++;
        }
        hide(sent + size);
      }
      return edits;
    });
  }
  function pem(text) {
    const BEGIN = "-----BEGIN ", END = "-----END ", RULE = "-----", edits = [];
    let done = 0, at = 0;
    while ((at = text.indexOf(BEGIN, at)) >= 0) {
      const label = text.slice(at + BEGIN.length, at + 80), shut = label.indexOf(RULE);
      if (shut < 0 || !label.slice(0, shut).includes("PRIVATE KEY")) { at += BEGIN.length; continue; }
      const last = text.indexOf(END, at), rule = last < 0 ? -1 : text.indexOf(RULE, last + END.length);
      while (at > done && /[\w.-]/.test(text[at - 1])) at--; // What is glued to it goes too.
      edits.push([at, rule < 0 ? text.length : rule + RULE.length]);
      done = at = edits.at(-1)[1];
    }
    return edits;
  }

  const WEB = ["http", "https", "ws", "wss"], URL_END = /[\s"<>`]/g;
  // `scheme://…` of any scheme but the web's, whose URLs netcapture.js maskUrl reads: the scheme is kept. The
  //   punctuation that closes a sentence or a bracket after it stays.
  function otherUrls(text) {
    const edits = [];
    let done = 0, at = 0;
    while ((at = text.indexOf("://", at)) >= 0) {
      let start = at;
      while (start > done && /[A-Za-z0-9+.-]/.test(text[start - 1])) start--;
      while (start < at && !/[A-Za-z]/.test(text[start])) start++;
      const scheme = text.slice(start, at).toLowerCase(), from = at + 3;
      at = from;
      if (scheme === "" || (WEB.includes(scheme) && !/\w/.test(text[start - 1] ?? ""))) continue;
      let end = find(URL_END, text, from);
      at = end;
      while (end > from && ")]},;.!:'\\".includes(text[end - 1])) end--;
      if (end === from || `${text.slice(from, end)}]` === MASK) continue;
      edits.push([from, end]);
      done = end;
    }
    return edits;
  }

  const NAME = /[\w.-]+/g, PAIR = /\n|&[\w.%[\]-]{1,64}=/g, SPACES = /[^\s]/g, SPACE = /\s/g, BLANKS = /[^ \t]/g, LINE = /\n/g;
  const LIST_END = /[,}\]\n]/g, WORD_END = /[&;,"'}\]\s]/g, TOKEN_END = /[\s"'<>`,;)}\]]/g, LINK_END = /[\s"'<>`\\]/g, MARK = /:\/\//g;
  const SOURCE = /\.(?:[cm]?[jt]s|[jt]sx|vue|svelte|html?|css|json|php|py|rb|go|rs|java)$/i;
  const BRACKETS = /(?:(?:\[|%5b)[\w.-]*(?:\]|%5d)){1,4}/iy;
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
  // `find` for one text, whose last answer per class is kept: names that share an end read up to it once.
  function finder(text) {
    const seen = new Map();
    return (re, from) => {
      const last = seen.get(re);
      if (last && last[0] <= from && from <= last[1]) return last[1];
      const to = find(re, text, from);
      seen.set(re, [from, to]);
      return to;
    };
  }
  // The value of the secret name text[start, end) as [from, to], or null. `ends` is the text's finder.
  // `name: value` and `name=value` go to the closing quote or the line's end, since a value may hold spaces;
  //   a weak name (key, code, access) only over one word that is not plain nor a short number. A form's next pair
  //   (`password=x&n=1`) ends a value too.
  function valueOf(text, start, end, ends) {
    const {nameClass} = globalThis.TrustyNetCapture;
    let name = text.slice(start, end);
    // A bracketed name (`card[number]`) is read whole first, then its first word alone.
    BRACKETS.lastIndex = end;
    const whole = BRACKETS.exec(text);
    if (whole) {
      const full = name + whole[0].replace(/%5b/gi, "[").replace(/%5d/gi, "]");
      if (nameClass(full)) [name, end] = [full, BRACKETS.lastIndex];
    }
    const scheme = /^(?:bearer|basic)$/i.test(name), strength = scheme ? "strong" : nameClass(name);
    if (!strength) return null;
    const strong = strength === "strong", source = SOURCE.test(name);
    let at = end;
    for (let i = 0; i < 4; i++) at += text[at] === "]" ? 1 : /^%5d$/i.test(text.slice(at, at + 3)) ? 3 : 0;
    const shut = quoteAt(text, at), mark = find(SPACES, text, shut ? shut.from : at), sep = text[mark];
    if (sep === ":" || sep === "=" || (sep === "," && shut && strong)) {
      PLACE.lastIndex = mark + 1;
      if (sep === ":" && (/(?:Error|Exception|Warning)$/.test(name) || (source && PLACE.test(text)))) return null;
      const value = find(SPACES, text, mark + 1), open = quoteAt(text, value);
      const from = open ? open.from : value;
      if (strong) {
        if (open) return [from, quoteEnd(text, open)];
        // An earlier pass masked this value whole when its list goes on (`[REDACTED], ok`).
        if (text.startsWith(MASK, from) && (shut || /[,;]/.test(text[from + MASK.length] ?? ""))) return null;
        return [from, ends(shut ? LIST_END : sep === "=" ? PAIR : LINE, from)];
      }
      if (text.startsWith(MASK, from)) return null;
      const to = open ? quoteEnd(text, open) : ends(WORD_END, from);
      const word = text.slice(from, text[to - 1] === ")" ? to - 1 : to);
      return plain(word) || /^[0-9]{0,4}$/.test(word) || ends(MARK, from) < to ? null : [from, to];
    }
    if (shut && strong && /[\w+/=-]/.test(text[shut.from] ?? "")) return [shut.from, find(TOKEN_END, text, shut.from)];
    return spaced(text, shut ? shut.from : end, {strong, scheme:scheme && name.toLowerCase(), source}, ends);
  }
  // The same for a name and a space alone. Two logged values are joined by one space and look like prose,
  //   so a strong name masks to the closing quote or the line's end, prose too; `Bearer` only the next word.
  function spaced(text, at, {strong, scheme, source}, ends) {
    if (source || !/[ \t]/.test(text[at] ?? "")) return null;
    const value = find(BLANKS, text, at), open = quoteAt(text, value);
    if (open) {
      const to = quoteEnd(text, open), inner = text.slice(open.from, to);
      return strong && !marks(inner) && (scheme !== "basic" || holds(inner)) ? [open.from, to] : null;
    }
    if (text.startsWith(MASK, value) && (scheme || !strong)) return null;
    const word = text.slice(value, find(SPACE, text, value)), token = text.slice(value, find(TOKEN_END, text, value));
    if (word === "" || marks(word) || inFrame(word)) return null;
    if (strong && !scheme) return [value, ends(LINE, value)];
    if (word.includes("://")) return null;
    if (scheme) return scheme === "bearer" || holds(token) ? [value, value + token.length] : null;
    return token === "" || /^[([]/.test(token) || plain(token) || /^[0-9]{0,4}$/.test(token) || marks(token) ? null
      : [value, value + token.length];
  }
  // The [from, to] of `spans` as edits of `text`, those that overlap or touch as one.
  function joined(text, spans) {
    const edits = [];
    for (const [from, to] of spans.sort((a, b) => a[0] - b[0])) {
      const last = edits.at(-1);
      if (last && from <= last[1]) last[1] = Math.max(last[1], to);
      else edits.push([from, to]);
    }
    return edits.filter(([from, to]) => to > from && text.slice(from, to) !== MASK);
  }
  // Where the value of every secret name sits. Each name is read, those inside a value too, since the value of one
  //   can be the name of the next.
  function keyedSpans(text) {
    const spans = [], ends = finder(text);
    let hit, last = 0;
    NAME.lastIndex = 0;
    while ((hit = NAME.exec(text))) {
      const end = NAME.lastIndex;
      if (text.startsWith("://", end)) { // maskUrl reads a web URL.
        if (/(?:^|[.-])(?:https?|wss?)$/i.test(hit[0].slice(-7))) NAME.lastIndex = find(LINK_END, text, end);
        continue;
      }
      const span = valueOf(text, hit.index, end, ends);
      if (span && span[1] > span[0] && span[1] > last) {
        spans.push(span);
        last = span[1];
      }
    }
    return spans;
  }

  // The first six with a body of 12 that is not a plain name (`npm_config_registry`); then those of trusty-common's
  //   secret_scrub.rs, by its length: 20 in all.
  const PREFIX = new RegExp("(?<![A-Za-z0-9])(?:(sk_live_|AIza|ya29\\.|npm_|SG\\.|hvs\\.)" +
    "|gh[pousr]_|github_pat_|glpat-|sk-|xox[abp]-|AKIA|ASIA)", "g");
  const BODY_END = /[^\w.-]/g;
  function prefixed(text) {
    const edits = [];
    let hit;
    PREFIX.lastIndex = 0;
    while ((hit = PREFIX.exec(text))) {
      const start = hit.index, from = start + hit[0].length;
      let end = find(BODY_END, text, from);
      const cut = text[end] === "\u2026" && end - from >= 4; // It was shortened.
      while (end > from && text[end - 1] === ".") end--;
      const long = hit[1] ? end - from >= 12 : end - start >= 20;
      if (cut || (long && (!hit[1] || /[0-9A-Z]/.test(text.slice(from, end))))) {
        edits.push([start, end]);
        PREFIX.lastIndex = end;
      } else if (long) PREFIX.lastIndex = end; // Read once: a run of `npm_` stays linear.
      else PREFIX.lastIndex = from;
    }
    return edits;
  }
  // Card numbers: 13 to 19 digits in groups split by one space or hyphen, with a card's first digit and check digit.
  const isCard = (n, lead) => n === 13 ? lead === "4" : n === 14 || n === 15 ? lead === "3"
    : n === 16 ? lead >= "2" && lead <= "6" : n >= 17 && n <= 19 && lead >= "4" && lead <= "6";
  function cards(text) {
    const GROUP = /[0-9]+/g, digit = i => { const c = text.charCodeAt(i) - 48; return c >= 0 && c <= 9 ? c : -1; };
    const edits = [];
    let hit;
    while ((hit = GROUP.exec(text))) {
      const start = hit.index;
      if (/^[0-9]\.$/.test(text.slice(Math.max(0, start - 2), start))) continue; // The decimals of a number.
      // `sum` is the check sum of the digits so far, `twin` the same with the last digit doubled.
      let from = start, to = GROUP.lastIndex, n = 0, sum = 0, twin = 0, card = -1;
      while (to > from && n + to - from <= 19) {
        for (n += to - from; from < to; from++) {
          const d = digit(from), next = twin + d;
          twin = sum + (d > 4 ? d * 2 - 9 : d * 2);
          sum = next;
        }
        if (sum % 10 === 0 && isCard(n, text[start])) card = to;
        if (text[to] !== " " && text[to] !== "-") break;
        from = to + 1;
        for (to = from; to - from <= 19 && digit(to) >= 0;) to++;
      }
      if (card < 0) continue;
      edits.push([start, card]);
      GROUP.lastIndex = card;
    }
    return edits;
  }

  const cased = s => /[A-Z]/.test(s) && /[a-z]/.test(s), digits = s => /[0-9]/.test(s);
  const token = s => cased(s) && (digits(s) || s.length <= MAX_LETTERS);
  const UUID = /(?<![A-Za-z0-9])[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}(?![A-Za-z0-9])/gi;
  const BASE64 = /([A-Za-z0-9+/]+)(={0,2})/g, BASE64_OR_URL = /(?:https?|wss?):\/\/[^\s"'<>`\\]*|([A-Za-z0-9+/]+)(={0,2})/g;
  const RUN_OR_URL = /(?:https?|wss?):\/\/[^\s"'<>`\\]*|[\w-]+/g;
  const least = (whole, at, end) => whole[at - 1] === "\u2026" || whole[end] === "\u2026" ? 16 : 32;
  // Unnamed tokens of 32 or more characters, or 16 beside the "…" a text is shortened with: base64 (`coded`, first),
  //   UUIDs, hex, letters with digits, letters of both cases (long names in code too). In a web URL netcapture.js has
  //   judged each part, so there only base64 with a `+` or padding is masked, and IDs stay.
  function coded(text) {
    const edits = [];
    function read(hit, whole, start, url) {
      const [all, body, pad] = hit, at = hit.index;
      if (body.length >= least(whole, at, at + all.length) && (pad || body.includes("+")
        ? (digits(body) && cased(body)) || (!url && token(body)) : !url && body.includes("/") && token(body))) {
        edits.push([start + at, start + at + all.length]);
      }
    }
    for (const hit of text.matchAll(BASE64_OR_URL)) {
      if (hit[1] !== undefined) read(hit, text, 0, false);
      else for (const part of hit[0].matchAll(BASE64)) read(part, hit[0], hit.index, true);
    }
    return edits;
  }
  function opaque(text) {
    const edits = [];
    for (const {0:all, index:at} of text.matchAll(RUN_OR_URL)) {
      const min = least(text, at, at + all.length);
      if (all.length < min || all.includes("://")) continue;
      const parts = [...all.matchAll(UUID)].map(m => [at + m.index, at + m.index + m[0].length]);
      for (const {0:p, index} of all.matchAll(/[A-Za-z0-9]+/g)) {
        if (p.length >= min && (/^[0-9a-f]+$/i.test(p) || (digits(p) && /[A-Za-z]/.test(p)) || token(p))) {
          parts.push([at + index, at + index + p.length]);
        }
      }
      if (parts.length > 0) edits.push(...parts.sort((a, b) => a[0] - b[0]));
      else if (token(all)) edits.push([at, at + all.length]);
    }
    return edits;
  }
  // The edits for the matches of the global `re`.
  const each = re => text => [...text.matchAll(re)].map(m => [m.index, m.index + m[0].length]);
  // Hex longer than a commit ID, as trusty-common's secret_scrub.rs has it.
  const longHex = each(/(?<![\w-])[0-9a-f]{41,}(?![\w-])/gi);
  const WORDS = /[\w-]+/g, CREDENTIAL = /(?:api_?key|token|secret|passw(?:or)?d|auth|bearer)$/i;
  const KNOWN = /^(?:gh[pousr]_|github_pat_|glpat-|sk-|xox[abp]-|AKIA|ASIA)/, HEX = /^[0-9a-f]{41,}$/i;
  // What stands between a credential's name and its value, and where that value ends.
  const JOINT = /(?:["'](?=[ \t]*[=:]))?[ \t]*([=:]?)[ \t]*["']?/y, VALUE_END = /[^\w+/=.-]|\.(?![\w+/=-])/g, DIGIT = /[0-9]/g;
  // The rules of scrub_secret_like, which the broker runs last: 16 or more characters after a credential's name, a
  //   known prefix, and long hex. `ends` keeps a run of names linear.
  function common(text) {
    const edits = [], ends = finder(text);
    let hit;
    WORDS.lastIndex = 0;
    while ((hit = WORDS.exec(text))) {
      const word = hit[0], end = WORDS.lastIndex;
      if (CREDENTIAL.test(word.slice(-8))) {
        JOINT.lastIndex = end;
        const sep = JOINT.exec(text)[1], from = JOINT.lastIndex, to = ends(VALUE_END, from);
        if (to - from < 16 || (!sep && ends(DIGIT, from) >= to)) continue;
        edits.push([from, WORDS.lastIndex = to]);
      } else if (HEX.test(word) || (word.length >= 20 && KNOWN.test(word))) edits.push([hit.index, end]);
    }
    return edits;
  }
  return {unmasked, edit, changes, cover, joined, each, keyedSpans, pem, otherUrls, prefixed, cards, coded, opaque, longHex, common};
})();
