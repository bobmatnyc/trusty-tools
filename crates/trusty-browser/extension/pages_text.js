// Replacing a named text range in a rich-text editor (page_replace_text, #14053).
// pages.js loads this file (importScripts in the worker; a script tag in tests). Top-level code touches no
// `chrome` API. pageReplaceText is injected by chrome.scripting.executeScript, so it is self-contained:
// Chrome serializes the function source and runs it in the document's isolated world.
globalThis.TrustyPageText = (() => {
  // Why: no other operation can name a range inside an editor, and an editor can lose a link or a mark while
  //   the call that caused it answers ok (#14053). The result is therefore compared with what was expected.
  // What: finds `find` in the visible text of the editable element `ref`, inside one block, and replaces it with
  //   `replace` ("" deletes it) as one edit: one beforeinput, then one execCommand (or, for a range that starts in a
  //   link or a mark, which that can drop, one change of the text nodes), unless the editor cancelled the beforeinput to apply
  //   the text itself. A no-break space matches a space, and collapsed white space
  //   counts as one space. `occurrence` (1-based, or null) chooses among several matches.
  //   Before the edit it answers, with nothing changed: StaleElement; NotEditable (not contenteditable);
  //   NotTypable (a secret editor, whose text a match would reveal, or one that does not keep the focus or the
  //   selection); TextNotFound or AmbiguousText with `matches`.
  //   After the edit it waits for the page to settle and compares the whole editor (text, links and `href`,
  //   inline elements, blocks, attributes) with the text before plus the replacement in the format of the
  //   range's first character. Equal answers ok; unchanged answers TextDropped; anything else answers
  //   TextDamaged with `cause`. Nothing is undone. EditorReplaced means the editor left the document, so the
  //   result could not be read.
  //   `before` and `after` are the touched blocks as markup built here, not the page's own: visible text, tag
  //   names and a link's href, never another attribute, a comment, hidden text or a secret field's content.
  // Test: tests/extension/test_replace_text.py; tests/js/pages.test.mjs
  //   `page_replace_text relays a refusal with its own fields only`.
  async function pageReplaceText(ref, find, replace, occurrence = null) {
    const el = globalThis.__trustyBrowserRefs?.resolve?.(ref);
    if (!el) return {error:"StaleElement"};
    if (el.isContentEditable !== true) return {error:"NotEditable"};
    let host = el;
    while (host.parentElement?.isContentEditable) host = host.parentElement;
    const doc = host.ownerDocument, view = doc.defaultView, root = host.getRootNode();
    const NBSP = String.fromCharCode(160), MARKUP = 4096;
    // The secret-field tokens of pages.js pageKeys, on one element.
    const SECRET = ["current-password","new-password","one-time-code"];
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
    // element that is not text, and {t:"<"} / {t:">"} around each block. `sig` names every inline element
    // around the character. White space the page collapses is one space, or absent at a block's edge.
    function scan() {
      const items = [];
      let open = true; // The next collapsible space would not be drawn.
      const edge = () => { if (items.at(-1)?.soft) items.pop(); open = true; };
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
              sig:[tag, attrs, node.textContent, ...path.map(p => p.sig)].join("\r")});
          } else if (css.display.startsWith("inline") || css.display === "contents" || css.display === "none") {
            children(node, [...path, {el:node, tag, sig:tag + "\n" + attrs}], unseen);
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
        let n = 0;
        while (n < want.length) {
          const item = items[i + n];
          if (item.t !== "char" || item.hidden || item.ch !== want[n] || !el.contains(item.node)) break;
          n++;
        }
        if (n === want.length) out.push([i, i + n - 1]);
      }
      return out;
    }

    // Comparable keys. A character also says whether it shares its link element with the one before it, so a
    // link split in two shows.
    const keys = items => items.map((item, i) => item.t === "char"
      ? ["char", item.ch, item.sig, item.link !== null && items[i - 1]?.link === item.link].join("\0")
      : item.t + "\0" + item.sig);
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
      return {span:found[(occurrence ?? 1) - 1], count:found.length};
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

    // The same edit on the text nodes themselves, then its input event. The page's own undo does not cover it.
    function direct(first, last) {
      const data = start.folds ? typed.replace(/^ | $/g, NBSP) : typed;
      const end = first.at + data.length, rest = doc.createRange();
      const alone = first.node === last.node;
      first.node.replaceData(first.at, (alone ? last.at + 1 : first.node.length) - first.at, data);
      if (!alone) {
        rest.setStart(first.node, end);
        rest.setEnd(last.node, last.at + 1);
        rest.deleteContents();
        // Inline elements the deletion left empty.
        for (let node = last.node, up; node !== host && !node.contains(first.node) && !node.textContent &&
             !node.firstElementChild; node = up) { up = node.parentNode; node.remove(); }
      }
      selection().collapse(first.node, end);
      host.dispatchEvent(new view.InputEvent("input", {bubbles:true, composed:true, inputType:"insertText", data:replace}));
    }

    if (withheld()) return {error:"NotTypable"};
    let picked = choose(scan());
    if (picked.refusal) return picked.refusal;
    host.focus();
    // Editors read the selection from a later selectionchange event, and may redraw on focus; the range is
    // found again until one selection holds.
    let items = null, first, last;
    for (let tries = 0; tries < 3 && !items; tries++) {
      const seen = scan();
      picked = choose(seen);
      if (picked.refusal) return picked.refusal;
      [first, last] = picked.span.map(i => seen[i]);
      selection().setBaseAndExtent(first.node, first.at, last.node, last.at + 1);
      await new Promise(done => setTimeout(done, 30));
      if (!host.isConnected) return {error:"StaleElement"};
      const now = scan();
      if (first.node.isConnected && last.node.isConnected && same(keys(seen), keys(now)) && holds(first, last)) items = now;
    }
    // The page ran since the first checks.
    if (withheld() || !items || !host.isContentEditable) return {error:"NotTypable"};

    const [from, to] = picked.span, start = items[from], old = keys(items);
    const wanted = keys([...items.slice(0, from),
      ...[...replace.replaceAll(NBSP, " ")].flatMap(c => c.split("")).map(ch => ({...start, ch})),
      ...items.slice(to + 1)]);
    // Where the page collapses white space, a run of spaces needs no-break spaces, as typing it gives.
    const typed = start.folds ? replace.replace(/ (?= )/g, NBSP) : replace;
    const inputType = replace ? "insertText" : "deleteContentBackward";
    // Settled: 100 ms with no change, at most 1 s.
    const settled = new Promise(done => {
      let quiet = setTimeout(finish, 100);
      const limit = setTimeout(finish, 1000);
      const observer = new view.MutationObserver(() => { clearTimeout(quiet); quiet = setTimeout(finish, 100); });
      observer.observe(root, {childList:true, subtree:true, characterData:true, attributes:true});
      function finish() { observer.disconnect(); clearTimeout(quiet); clearTimeout(limit); done(); }
    });
    // execCommand fires no beforeinput, so a handler that owns the edit is given one, as pageKeys does for fields.
    const go = host.dispatchEvent(new view.InputEvent("beforeinput", {bubbles:true, cancelable:true, composed:true,
      inputType, data:replace || null, targetRanges:[new view.StaticRange({startContainer:first.node,
        startOffset:first.at, endContainer:last.node, endOffset:last.at + 1})]}));
    if (go && !withheld() && first.node.isConnected && last.node.isConnected && holds(first, last)) {
      // Chrome's insertText can put text that holds a space outside the link or mark it starts in, and can
      // drop a link that holds a mark.
      if (replace && start.path.length) direct(first, last);
      else doc.execCommand(replace ? "insertText" : "delete", false, typed);
    }
    await settled;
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
