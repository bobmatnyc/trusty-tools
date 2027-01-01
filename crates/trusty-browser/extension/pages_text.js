// Replacing a named text range in a rich-text editor (page_replace_text, #14053).
// pages.js loads this file (importScripts in the worker; a script tag in tests). Top-level code touches no
// `chrome` API. pageReplaceText is injected by chrome.scripting.executeScript, so it is self-contained:
// Chrome serializes the function source and runs it in the document's isolated world.
globalThis.TrustyPageText = (() => {
  // Why: no other operation can name a range inside an editor, and an editor can lose a link or a mark while
  //   the call that caused it answers ok (#14053). The result is therefore compared with what was expected.
  // What: finds `find` in the visible text of the editable element `ref`, inside one block, and replaces it with
  //   `replace` ("" deletes it, links in it included) as one edit. A range that starts at the edge of a link or
  //   mark is offered as a paste of that whole link or mark, which editors that keep a document of their own
  //   take with its href; the event carries its own data and the system clipboard is not used. Any other range,
  //   and a paste nobody took, is one beforeinput and one execCommand, which the native undo covers.
  //   A no-break space matches a space, and collapsed white space counts as one space. `occurrence` (1-based, or
  //   null) chooses among several matches.
  //   Before the edit it answers, with nothing changed: StaleElement; NotEditable (not contenteditable);
  //   NotTypable (a secret editor, whose text a match would reveal, or one that does not keep the focus or the
  //   selection); TextNotFound, AmbiguousText, LinkInRange (the text would replace all of a link it does not
  //   go into) or EmbeddedContent (an element with no text, an SVG or a button is in or touches what would be
  //   replaced, or the link or mark to rebuild holds an image), each with `matches`.
  //   After the edit it watches until 500 ms pass with no change, at most 3 s, and compares the whole editor (text, links and `href`,
  //   inline elements, blocks, attributes) with the text before plus the replacement in the format of the
  //   range's first character. Equal answers ok; no change seen answers TextDropped (a later one is possible); anything else answers
  //   TextDamaged with `cause`. Nothing is undone. EditorReplaced means the editor left the document, so the
  //   result could not be read.
  //   `before` and `after` are the touched blocks as markup built here, not the page's own: visible text, tag
  //   names and a link's href, never another attribute, a comment, hidden text or a secret field's content.
  // Test: tests/extension/test_replace_text.py; tests/js/pages.test.mjs
  //   `page_replace_text relays a refusal with its own fields only`.
  async function pageReplaceText(ref, find, replace, occurrence = null, pin) {
    const left = () => pin !== undefined && location.href !== pin; // #14813: the page left the attached address.
    if (left()) return {error:"DocumentChanged"};
    const el = globalThis.__trustyBrowserRefs?.resolve?.(ref);
    if (!el) return {error:"StaleElement"};
    if (el.isContentEditable !== true) return {error:"NotEditable"};
    let host = el;
    while (host.parentElement?.isContentEditable) host = host.parentElement;
    const doc = host.ownerDocument, view = doc.defaultView, root = host.getRootNode();
    const NBSP = String.fromCharCode(160), MARKUP = 4096, QUIET = 500, LIMIT = 3000;
    // The secret-field tokens of pages.js pageKeys, on one element; keep the list identical to its copy (#14496).
    const SECRET = ["current-password","new-password","one-time-code",
      "cc-number","cc-csc","cc-exp","cc-exp-month","cc-exp-year"];
    const secret = node => (node.localName === "input" && node.type === "password") ||
      (node.getAttribute("autocomplete") || "").toLowerCase().split(/[\t\n\f\r ]+/).some(t => SECRET.includes(t));
    const withheld = () => {
      for (let node = el; node; node = node.parentElement) if (secret(node)) return true;
      return false;
    };
    // An element whose content is not this editor's text.
    const ATOMS = ["br","hr","img","picture","video","audio","canvas","svg","math","iframe","object","embed","input",
      "textarea","select","button","script","style","template"];
    const attributes = node => [...node.attributes].map(a => a.name + "=" + a.value).sort().join("\n");

    // The editor as a flat list: {t:"char", ch, raw, node, at, hidden, path, sig, link}, {t:"atom"} for an
    // element that is not text, {t:"empty"} for an inline element with none, and {t:"<"} / {t:">"} around each block. `sig` names every inline element
    // around the character. White space the page collapses is one space, or absent at a block's edge.
    function scan() {
      const items = [];
      let open = true; // The next collapsible space would not be drawn.
      // An inline element with no text: an icon or a bookmark, which an edit can drop unseen.
      const bare = (own, path, hidden) => ({t:"empty", tag:own.tag, path, hidden,
        link:[...path, own].findLast(p => p.tag === "a")?.el ?? null, sig:[own, ...path].map(p => p.sig).join("\r")});
      const edge = () => {
        const cut = items.at(-1)?.soft && items.pop(), own = cut && cut.path.at(-1);
        if (own && !items.at(-1)?.path?.some(p => p.el === own.el)) items.push(bare(own, cut.path.slice(0, -1), cut.hidden));
        open = true;
      };
      // A last <br> only keeps an empty line open; browsers and editors add and drop it freely.
      const close = () => { edge(); if (items.at(-1)?.tag === "br") items.pop(); };
      function text(node, path, hidden) {
        const keep = view.getComputedStyle(node.parentElement).whiteSpaceCollapse || "collapse";
        const sig = path.map(p => p.sig).join("\r"), link = path.findLast(p => p.tag === "a")?.el ?? null;
        for (let at = 0; at < node.data.length; at++) {
          const raw = node.data[at];
          const soft = keep === "collapse" ? /[ \t\n\r\f]/.test(raw) : keep === "preserve-breaks" && /[ \t]/.test(raw);
          if (soft && open) continue;
          items.push({t:"char", ch:soft || raw === NBSP ? " " : raw, raw:soft ? " " : raw, soft, node, at, hidden,
            path, sig, link, folds:keep === "collapse"});
          open = soft;
        }
      }
      function children(parent, path, hidden) {
        for (const node of parent.childNodes) {
          if (node.nodeType === 3) { text(node, path, hidden); continue; }
          if (node.nodeType !== 1) continue;
          const tag = node.localName, css = view.getComputedStyle(node), attrs = attributes(node);
          const gone = hidden || css.display === "none", unseen = gone || css.visibility !== "visible";
          if (ATOMS.includes(tag) || !node.isContentEditable || secret(node)) {
            if (tag === "br") edge(); else open = false;
            items.push({t:"atom", tag, path, hidden:unseen,
              link:path.findLast(p => p.tag === "a")?.el ?? null,
              sig:[tag, node.outerHTML, ...path.map(p => p.sig)].join("\r")});
          } else if (css.display.startsWith("inline") || css.display === "contents" || css.display === "none") {
            const count = items.length;
            children(node, [...path, {el:node, tag, sig:tag + "\n" + attrs}], unseen);
            if (items.length === count) items.push(bare({el:node, tag, sig:tag + "\n" + attrs}, path, unseen));
          } else {
            edge();
            items.push({t:"<", tag, sig:tag + "\n" + attrs});
            children(node, path, unseen);
            close();
            items.push({t:">", tag, sig:tag});
          }
        }
      }
      children(host, [], view.getComputedStyle(host).visibility !== "visible");
      close();
      return items;
    }

    // Every place `find` starts, as [first, last] item indexes, overlapping ones included: visible text of
    // `el`, within one block and with nothing but characters between.
    function matches(items) {
      const want = find.replaceAll(NBSP, " "), out = [];
      for (let i = 0; i + want.length <= items.length; i++) {
        let n = 0, at = i;
        while (n < want.length) {
          const item = items[at];
          if (n && item?.t === "empty") { at++; continue; }
          if (item?.t !== "char" || item.hidden || item.ch !== want[n] || !el.contains(item.node)) break;
          n++; at++;
        }
        if (n === want.length) out.push([i, at - 1]);
      }
      return out;
    }

    // Comparable keys. Each also says whether the item shares its link element with the one before it, so a link
    // split in two shows, at an image too.
    const keys = items => items.map((item, i) => [item.t, item.ch, item.sig,
      !!item.link && items[i - 1]?.link === item.link].join("\0"));
    const same = (a, b) => a.length === b.length && a.every((key, i) => key === b[i]);

    // Items [from, to], widened to whole blocks, as markup.
    function markup(items, from, to) {
      const block = item => item?.t === "<" || item?.t === ">";
      let lo = Math.max(0, Math.min(from, items.length - 1)), hi = Math.min(Math.max(to, lo), items.length - 1);
      while (lo > 0 && !block(items[lo - 1])) lo--;
      while (hi < items.length - 1 && !block(items[hi + 1])) hi++;
      if (items[lo - 1]?.t === "<") lo--;
      if (items[hi + 1]?.t === ">") hi++;
      const escape = s => s.replace(/[&<>"]/g, c => ({"&":"&amp;", "<":"&lt;", ">":"&gt;", '"':"&quot;"})[c])
        .replaceAll(NBSP, "&nbsp;");
      const tagOf = p => p.tag === "a" && p.el.href ? `<a href="${escape(String(p.el.href).slice(0, 2048))}">` : `<${p.tag}>`;
      let out = "", inline = [];
      const blocks = [];
      const enter = path => {
        let keep = 0;
        while (keep < inline.length && inline[keep].el === path[keep]?.el) keep++;
        for (const p of inline.slice(keep).reverse()) out += `</${p.tag}>`;
        for (const p of path.slice(keep)) out += tagOf(p);
        inline = path;
      };
      for (const item of items.slice(lo, hi + 1)) {
        if (item.hidden) continue;
        enter(item.path ?? []);
        if (item.t === "char") out += escape(item.raw);
        else if (item.t === "empty") out += `<${item.tag}></${item.tag}>`;
        else if (item.t === "atom") out += `<${item.tag}>`;
        else if (item.t === "<") { blocks.push(item.tag); out += `<${item.tag}>`; }
        else if (blocks.length) out += `</${blocks.pop()}>`;
      }
      enter([]);
      while (blocks.length) out += `</${blocks.pop()}>`;
      return out.length > MARKUP ? out.slice(0, MARKUP - 1) + "\u2026" : out;
    }

    // The chosen match, or the refusal.
    function choose(items) {
      const found = matches(items);
      if (!found.length || (occurrence !== null && occurrence > found.length)) {
        return {refusal:{error:"TextNotFound", matches:found.length}};
      }
      if (occurrence === null && found.length > 1) return {refusal:{error:"AmbiguousText", matches:found.length}};
      const span = found[(occurrence ?? 1) - 1];
      // "" asks for the range to go, links included.
      if (replace && drops(items, ...span)) return {refusal:{error:"LinkInRange", matches:found.length}};
      if (blocked(items, ...span)) return {refusal:{error:"EmbeddedContent", matches:found.length}};
      return {span, count:found.length};
    }
    const selection = () => root.getSelection?.() ?? doc.getSelection();
    const focused = () => root.activeElement !== null && host.contains(root.activeElement);
    const flat = s => s.replaceAll(NBSP, " ").replace(/\s+/g, " ");
    // True while the page's selection covers exactly the characters first..last.
    function holds(first, last) {
      const now = selection();
      if (!focused() || !now?.rangeCount) return false;
      const range = now.getRangeAt(0), own = doc.createRange();
      own.setStart(first.node, first.at);
      own.setEnd(last.node, last.at + 1);
      return range.comparePoint(first.node, first.at) === 0 && range.comparePoint(last.node, last.at + 1) === 0 &&
        flat(range.toString()) === flat(own.toString());
    }

    // Items [lo, hi] as HTML and as text, with `replace` in place of from..to. Elements are cloned bare, so a
    // link and a mark keep every attribute.
    function rich(items, lo, hi, from, to) {
      const out = doc.createElement("div"), chars = [];
      items.slice(lo, hi + 1).forEach((item, i) => {
        if (lo + i === from) for (const raw of typed) chars.push({raw, path:start.path});
        if (lo + i < from || lo + i > to) chars.push(item);
      });
      let path = [], at = [out];
      chars.forEach(({raw, path:next}, i) => {
        let keep = 0;
        while (keep < path.length && path[keep].el === next[keep]?.el) keep++;
        at.length = keep + 1;
        for (const {el:from} of next.slice(keep)) at.push(at.at(-1).appendChild(from.cloneNode(false)));
        path = next;
        // HTML folds a run of spaces and drops one at either end, so those go as no-break spaces, as a copy does.
        at.at(-1).append(raw === " " && [undefined, " "].includes(chars[i + 1]?.raw) || !i && raw === " " ? NBSP : raw);
      });
      return {html:out.innerHTML, text:chars.map(c => c.raw).join("")};
    }
    // Why: insertText puts text at the edge of a link or mark outside it, in Chrome and in ProseMirror alike.
    // What: null when the range is plain text there, or strictly inside one text node. Else the range widened to
    //   the whole outermost inline element it starts in, which is what gets replaced; false when that
    //   element holds anything but visible text.
    function widen(items, from, to) {
      const [first, last] = [items[from], items[to]], outer = first.path[0]?.el;
      const near = i => items[i]?.t === "char" && items[i].node === first.node;
      if (!replace || !outer || (first.node === last.node && near(from - 1) && near(to + 1))) return null;
      const within = item => item?.path?.[0]?.el === outer;
      let lo = from, hi = to;
      while (within(items[lo - 1])) lo--;
      if (within(items[to])) while (within(items[hi + 1])) hi++;
      return items.slice(lo, hi + 1).every(item => item.t === "char" && !item.hidden) && [lo, hi];
    }
    // True when the edit would take or split something that is no text: an empty element, an SVG or a button in the
    // range or touching what is replaced, which Chrome deletes or breaks with it, or anything but text in a link or
    // mark that has to be rebuilt.
    function blocked(items, from, to) {
      const whole = widen(items, from, to), [lo, hi] = whole || [from, to];
      return whole === false || items.slice(Math.max(0, lo - 1), hi + 2)
        .some(item => item.t === "empty" || item.tag === "svg" || item.tag === "button");
    }
    // Why: beside a deleted range Chrome turns a space into a no-break space, and puts the new content inside an
    //   inline element that follows. What: [lo, hi] grown over spaces and whole inline elements up to and with one
    //   plain character, or to the block's edge; not grown on a side where anything else is in the way.
    function spaced(items, [lo, hi]) {
      const char = item => item?.t === "char" && !item.hidden && !/[\ud800-\udfff]/.test(item.ch);
      const outer = item => item.path[0]?.el;
      const reach = (i, step) => {
        for (let end = i + step; ; end += step) {
          const item = items[end];
          if (!item || item.t === "<" || item.t === ">") return end - step;
          if (!char(item)) return i;
          if (!outer(item) && item.ch !== " ") return end === i + step ? i : end;
        }
      };
      return [reach(lo, -1), reach(hi, 1)];
    }
    // True when from..to holds all of a link other than the one the replacement goes into. Neighbouring elements
    // with the same attributes are one link: some editors draw a link once per format.
    function drops(items, from, to) {
      const outside = new Set(items.filter((item, i) => (i < from || i > to) && !item.hidden && item.t !== "empty").map(item => item.link));
      const range = items.slice(from, to + 1), own = item => item.link && attributes(item.link);
      const after = own(range[0]) ? range.findIndex(item => own(item) !== own(range[0])) : 0;
      return after >= 0 && range.slice(after).some(item => item.link && item.link !== range[0].link && !outside.has(item.link));
    }

    if (withheld()) return {error:"NotTypable"};
    let picked = choose(scan());
    if (picked.refusal) return picked.refusal;
    host.focus();
    // Editors read the selection from a later selectionchange event, and may redraw on focus; the range is
    // found again until one selection holds.
    let items = null, whole, start, typed, first, last;
    const select = (list, [lo, hi]) => {
      [first, last] = [list[lo], list[hi]];
      selection().setBaseAndExtent(first.node, first.at, last.node, last.at + 1);
    };
    for (let tries = 0; tries < 3 && !items; tries++) {
      const seen = scan();
      picked = choose(seen);
      if (picked.refusal) return picked.refusal;
      whole = widen(seen, ...picked.span);
      select(seen, whole ?? picked.span);
      await new Promise(done => setTimeout(done, 30));
      if (!host.isConnected) return {error:"StaleElement"};
      const now = scan();
      if (first.node.isConnected && last.node.isConnected && same(keys(seen), keys(now)) && holds(first, last)) items = now;
    }
    // The page ran since the first checks.
    if (left()) return {error:"PageMoved"};
    if (withheld() || !items || !host.isContentEditable) return {error:"NotTypable"};

    const [from, to] = picked.span, old = keys(items);
    start = items[from];
    const wanted = keys([...items.slice(0, from),
      ...[...replace.replaceAll(NBSP, " ")].flatMap(c => c.split("")).map(ch => ({...start, ch})),
      ...items.slice(to + 1)]);
    // Where the page collapses white space, a run of spaces needs no-break spaces, as typing it gives.
    typed = start.folds ? replace.replace(/ (?= )/g, NBSP) : replace;
    // Settled: QUIET ms with no change, at most LIMIT ms.
    const settled = new Promise(done => {
      let quiet = setTimeout(finish, QUIET);
      const limit = setTimeout(finish, LIMIT);
      const observer = new view.MutationObserver(() => { clearTimeout(quiet); quiet = setTimeout(finish, QUIET); });
      observer.observe(root, {childList:true, subtree:true, characterData:true, attributes:true});
      function finish() { observer.disconnect(); clearTimeout(quiet); clearTimeout(limit); done(); }
    });
    const ready = () => !left() && !withheld() && first.node.isConnected && last.node.isConnected && holds(first, last);
    // execCommand fires no paste and no beforeinput, so a handler that owns the edit is given one, as pageKeys
    // does for fields. False when the page took the edit over or moved the selection.
    const offer = (inputType, more) => host.dispatchEvent(new view.InputEvent("beforeinput", {bubbles:true,
      cancelable:true, composed:true, inputType, ...more, targetRanges:[new view.StaticRange({
        startContainer:first.node, startOffset:first.at, endContainer:last.node, endOffset:last.at + 1})]})) && ready();
    if (whole) {
      // A paste is how every editor takes text with its link and marks. The event carries its own data; the
      // system clipboard is neither read nor written.
      const clip = rich(items, ...whole, from, to), data = new view.DataTransfer();
      data.setData("text/html", clip.html);
      data.setData("text/plain", clip.text);
      if (host.dispatchEvent(new view.ClipboardEvent("paste", {bubbles:true, cancelable:true, composed:true,
        clipboardData:data})) && ready() && offer("insertFromPaste", {dataTransfer:data})) {
        const wide = spaced(items, whole);
        select(items, wide);
        doc.execCommand("insertHTML", false, rich(items, ...wide, from, to).html);
      }
    } else if (offer(replace ? "insertText" : "deleteContentBackward", {data:replace || null})) {
      doc.execCommand(replace ? "insertText" : "delete", false, typed);
    }
    await settled;
    if (left()) return {error:"PageMoved"}; // #14813: what the editor holds now is another route's.
    if (!host.isConnected || !el.ownerDocument.defaultView) return {error:"EditorReplaced"};

    const after = scan(), got = keys(after), hide = withheld();
    const shown = (list, a, b) => hide ? "" : markup(list, a, b);
    if (same(got, wanted)) {
      return {ok:true, view:{matches:picked.count, before:shown(items, from, to),
        after:shown(after, from, from + Math.max(0, replace.length - 1))}};
    }
    if (same(got, old)) {
      return {error:"TextDropped", typed:[...replace].length, accepted:0, entered:""};
    }
    // The blocks from the first to the last item that is not as expected, the range included.
    let head = 0, tail = 0;
    while (head < got.length && head < wanted.length && got[head] === wanted[head]) head++;
    while (tail < got.length - head && tail < wanted.length - head && got.at(-1 - tail) === wanted.at(-1 - tail)) tail++;
    const shift = replace.length - (to - from + 1);
    const part = (list, i) => list.map(key => key.split("\0")).filter(k => k[0] === "char").map(k => k[i]).join("\0");
    const links = list => list.map(key => key.split("\0")).filter(k => k[0] === "char")
      .map(k => k[2].split("\r").filter(s => s.startsWith("a\n")).join("\r") + k[3]).join("\0");
    const cause = part(got, 1) !== part(wanted, 1) ? "The text is not the text expected"
      : links(got) !== links(wanted) ? "A link was lost, split or changed"
      : part(got, 2) !== part(wanted, 2) ? "The formatting changed" : "The blocks or embedded content changed";
    return {error:"TextDamaged", cause, matches:picked.count,
      before:shown(items, Math.min(from, head), Math.max(to, wanted.length - 1 - tail - shift)),
      after:shown(after, Math.min(from, head), Math.max(from, got.length - 1 - tail))};
  }
  return {pageReplaceText};
})();
