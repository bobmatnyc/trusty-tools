// What a network capture must hide of the active extra request headers (#14102).
// Why: a server may echo a header's value anywhere, and netcapture.js's own rules can cut it
//   (`token=CANARY one two` becomes `token=[REDACTED] one two`), after which nobody recognises the rest. So the
//   exact values are masked here, before any other rule. The broker masks again (src/pages_netcap_masks.rs).
// What: headers.js `add`s a set's values before it installs the rules and `remove`s them once the rules are gone.
//   `watch` answers one capture's masks: every active value, each later one, and none is ever taken out, so a
//   clear during the capture unmasks nothing. `text` masks a string, `json` a parsed body. Found, as in the
//   broker: the raw value; percent-encoded, repeated too, `+` for a space; JSON-escaped (a quote at most four
//   layers deep, a backslash three); and the part after an authorization scheme alone. Not found: base64, hex, a
//   hash, HTML entities, another letter case, a value split over fields. Values stay in memory only.
// Test: tests/extension/test_header_masks.mjs.
globalThis.TrustyHeaderMasks = (() => {
  const MASK = "[REDACTED]";
  const SCHEMES = ["apikey", "basic", "bearer", "digest", "dpop", "token"];
  // Most backslashes read as one escape: a quote four JSON layers deep has 15.
  const MAX_ESCAPE = 16;
  // Most steps one string may cost. The page controls the text; past this the whole string is masked.
  const MAX_WORK = 40e6;
  const [SPACE, PLUS, PERCENT, BACKSLASH, QUOTE, SLASH] = [..." +%\\\"/"].map(c => c.charCodeAt(0));
  // set key -> its values; every running capture's list.
  const active = new Map(), captures = new Set();

  // The value, and of `<scheme> <rest>` the rest alone.
  function forms(value) {
    const at = value.indexOf(" ");
    const rest = at > 0 && SCHEMES.includes(value.slice(0, at).toLowerCase()) ? value.slice(at + 1).trimStart() : "";
    return [value, rest].filter(Boolean);
  }
  const digit = c => c >= 48 && c <= 57 ? c - 48 : c >= 65 && c <= 70 ? c - 55 : c >= 97 && c <= 102 ? c - 87 : -1;
  function hex(text, i) {
    if (i + 2 > text.length) return -1;
    const high = digit(text.charCodeAt(i)), low = digit(text.charCodeAt(i + 1));
    return high < 0 || low < 0 ? -1 : high * 16 + low;
  }
  // Adds to `out` the position after each spelling of the character `want` at `at`; returns the steps it took.
  function spellings(text, at, want, out) {
    const first = text.charCodeAt(at);
    let steps = 1;
    if (first === want || (want === SPACE && first === PLUS)) out.push(at + 1);
    if (first === PERCENT) {
      for (let i = at + 1; ; i += 2, steps++) {
        const code = hex(text, i);
        if (code === want) out.push(i + 2);
        if (code !== PERCENT) break;
      }
    }
    if (first === BACKSLASH) {
      let run = 1;
      while (run < MAX_ESCAPE && text.charCodeAt(at + run) === BACKSLASH) run++;
      steps += run;
      const after = at + run;
      if (want === BACKSLASH) for (const n of [2, 4, 8]) if (n <= run) out.push(at + n);
      if ((want === QUOTE || want === SLASH) && text.charCodeAt(after) === want) out.push(after + 1);
      if (text.startsWith("u00", after) && hex(text, after + 3) === want) out.push(after + 5);
    }
    return steps;
  }
  // Where the longest spelling of `value` that starts at `at` ends, else -1. `%25` is ambiguous, so every reading
  //   is followed.
  function matchEnd(text, at, value, work) {
    let reached = [at], next = [];
    for (let i = 0; i < value.length; i++) {
      const want = value.charCodeAt(i);
      // One reading and no escape: a list per character made MAX_WORK cost over a second.
      if (reached.length === 1) {
        const c = text.charCodeAt(reached[0]);
        if (c !== PERCENT && c !== BACKSLASH) {
          work.left -= 1;
          if (work.left < 0 || (c !== want && (want !== SPACE || c !== PLUS))) return -1;
          reached[0] += 1;
          continue;
        }
      }
      for (const from of reached) work.left -= spellings(text, from, want, next);
      if (next.length === 0 || work.left < 0) return -1;
      if (next.length > 1) next = [...new Set(next)];
      [reached, next] = [next, reached];
      next.length = 0;
    }
    return reached.reduce((a, b) => Math.max(a, b));
  }
  function maskText(list, text) {
    if (list.size === 0 || text === "") return text;
    const starts = new Set([PERCENT, BACKSLASH]), work = {left:MAX_WORK};
    for (const value of list) {
      starts.add(value.charCodeAt(0));
      if (value.charCodeAt(0) === SPACE) starts.add(PLUS);
    }
    let out = "", copied = 0, at = 0;
    while (at < text.length) {
      let end = -1;
      if (starts.has(text.charCodeAt(at))) {
        for (const value of list) end = Math.max(end, matchEnd(text, at, value, work));
        if (work.left < 0) return MASK;
      }
      if (end < 0) { at++; continue; }
      out += text.slice(copied, at) + MASK;
      copied = at = end;
    }
    return copied === 0 ? text : out + text.slice(copied);
  }
  // A parsed JSON value with every string, key and equal number masked, and `depth` layers of JSON inside strings.
  //   The raw text is never edited: `1234` replaced there is no longer JSON, and the whole body would be lost.
  function maskJson(list, value, depth, tooDeep, st) {
    const inside = v => maskJson(list, v, depth, tooDeep, st);
    if (Array.isArray(value)) return value.map(inside);
    if (value && typeof value === "object") {
      return Object.fromEntries(Object.entries(value).map(([k, v]) => {
        const key = maskText(list, k);
        if (key !== k) st.hits += 1;
        return [key, inside(v)];
      }));
    }
    if (typeof value === "number") {
      if (![...list].some(v => Number(v) === value)) return value;
      st.hits += 1;
      return MASK;
    }
    if (typeof value !== "string") return value;
    let text = value;
    if (depth > 0 && /^\s*[{[]/.test(value)) {
      let inner;
      try { inner = JSON.parse(value); } catch { inner = null; }
      if (inner !== null && !tooDeep(inner, 1)) {
        const sub = {hits:0}, out = maskJson(list, inner, depth - 1, tooDeep, sub);
        if (sub.hits > 0) text = JSON.stringify(out);
      }
    }
    text = maskText(list, text);
    if (text !== value) st.hits += 1;
    return text;
  }
  // One capture's masks. `list` only grows.
  function masksOf(list) {
    return {
      text:v => maskText(list, String(v)),
      json:(value, depth, tooDeep, st) => maskJson(list, value, depth, tooDeep, st),
      empty:() => list.size === 0,
      end() { captures.delete(list); },
    };
  }
  return {
    MAX_WORK,
    add(key, values) {
      const all = values.flatMap(forms);
      active.set(key, all);
      for (const list of captures) for (const value of all) list.add(value);
    },
    remove(key) { active.delete(key); },
    watch() {
      const list = new Set([...active.values()].flat());
      captures.add(list);
      return masksOf(list);
    },
    // No values: what a caller outside a capture masks with.
    none:masksOf(new Set()),
  };
})();
