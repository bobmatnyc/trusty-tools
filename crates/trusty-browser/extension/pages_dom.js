// #14814: the full DOM of the page the owner attached to an Architect message (page_dom), in pages.
// Why: page_read shows elements and drawn text, masked. The owner lets the Architect read all of an attached page, so
//   this read hides nothing. A reply that is not whole must therefore name what is missing.
// What: `pageDom` writes one document as markup. `worker` joins the documents into one snapshot at the first call and
//   cuts every page of the read from it, so no page can mix two states. The snapshot is in this worker's memory only.
//   It goes after KEEP_MS without use, at a new read of the tab, at the user's Cancel, at the end of the grant or the
//   link, and when the page changed. Top-level code touches no `chrome` API.
// Test: tests/js/pages_dom.test.mjs; real Chromium in tests/extension/test_page_dom.mjs.
globalThis.TrustyPageDom = (() => {
  // Injected, so self-contained. `mark` is random per read: what starts with it is from here, never from the page.
  // What: with `pin`, answers DocumentChanged at another address. Returns the markup of the document, the
  //   same-origin frames and every shadow root in it, at most `room` characters and `ms` milliseconds, and counts of
  //   what is not in it. `frames` holds the place (pages_read.js pageFrames) of each frame it could not enter.
  // A field whose state is not what its attributes say gets that state as an attribute `<mark>-...`, unmasked.
  // Test: `the markup has attributes, late nodes, both kinds of shadow root and same-origin frames`.
  function pageDom(pin, mark, room, ms) {
    if (pin !== null && location.href !== pin) return {error:"DocumentChanged"};
    // A page can hide any property of a <form> or document behind a field's name; the prototype has the real one.
    const dom = (node, name) => {
      const proto = Object.getPrototypeOf(node);
      return name in proto ? Reflect.get(proto, name, node) : node[name];
    };
    const end = performance.now() + ms, out = [], frames = [];
    const seen = {embed:0, closed_shadow:0, still_loading:0, size_limit:0, time_limit:0, replaced_characters:0};
    let left = room;
    const put = text => {
      if (text.length > left) {
        seen.size_limit = 1;
        text = text.slice(0, left);
      }
      left -= text.length;
      out.push(text);
    };
    const note = text => "<!--" + mark + " " + text + "-->";
    const escaped = text => text.replace(/[&<>\u00a0]/g, c => ({"&":"&amp;", "<":"&lt;", ">":"&gt;"})[c] ?? "&nbsp;");
    const attribute = (name, value) => " " + name + '="' + escaped(String(value)).replaceAll('"', "&quot;") + '"';
    const under = (place, last) => place ? place + "/" + last : last;
    const segment = (parent, view) => {
      for (let i = 0; i < parent.length; i++) if (parent[i] === view) return String(i);
      return "?"; // In a shadow tree.
    };
    const placeOf = view => view === view.top ? "" : under(placeOf(view.parent), segment(view.parent, view));
    const HTML = "http://www.w3.org/1999/xhtml";
    const RAW = ["script","style","xmp","iframe","noembed","noframes","plaintext","noscript"];
    const VOID = ["area","base","br","col","embed","hr","img","input","link","meta","source","track","wbr","frame","param"];
    const BY_ATTRIBUTE = ["checkbox","radio","submit","reset","button","image","hidden"];
    function state(el, tag) {
      const has = name => Element.prototype.hasAttribute.call(el, name);
      const live = (name, value) => attribute(mark + "-" + name, value);
      if (tag === "option") return el.selected !== has("selected") ? live("selected", el.selected) : "";
      if (tag === "textarea") return el.value !== el.defaultValue ? live("value", el.value) : "";
      if (tag !== "input") return "";
      let more = "";
      if (el.type === "file") more = el.files?.length ? live("files", JSON.stringify([...el.files].map(f => f.name))) : "";
      else if (!BY_ATTRIBUTE.includes(el.type) && el.value !== el.defaultValue) more = live("value", el.value);
      if (["checkbox","radio"].includes(el.type)) {
        if (el.checked !== has("checked")) more += live("checked", el.checked);
        if (el.indeterminate && el.type === "checkbox") more += live("indeterminate", true);
      }
      return more;
    }
    // What is still to write, the next one last: a string, or a node whose siblings follow it.
    const todo = [];
    const enter = (doc, view, place) => {
      if (dom(doc, "readyState") === "loading") seen.still_loading++;
      todo.push({node:dom(doc, "firstChild"), view, place});
    };
    function element(el, at) {
      const html = dom(el, "namespaceURI") === HTML, local = dom(el, "localName"), prefix = dom(el, "prefix");
      const name = prefix ? prefix + ":" + local : local, tag = html ? local : "";
      let start = "<" + name;
      for (const {name:key, value} of dom(el, "attributes")) start += attribute(key, value);
      put(start + (html ? state(el, tag) : "") + ">");
      const body = []; // In the order it is written.
      let root = null;
      if (html) {
        try { root = chrome.dom.openOrClosedShadowRoot(el); } catch {
          root = dom(el, "shadowRoot");
          if (!root) seen.closed_shadow++;
        }
      }
      if (root) body.push(note("shadow " + dom(root, "mode")), {...at, raw:false, node:dom(root, "firstChild")}, note("end"));
      if (["iframe","frame","object","embed"].includes(tag)) {
        let inner = null, view = null;
        try { view = el.contentWindow ?? null; } catch { view = null; }
        try { inner = (tag === "embed" ? el.getSVGDocument?.() : el.contentDocument) ?? null; } catch { inner = null; }
        if (inner) {
          const place = under(at.place, view ? segment(at.view, view) : "?");
          body.push(note("frame"), {inner, view:dom(inner, "defaultView") ?? view, place}, note("end"));
        } else if (view) {
          const place = under(at.place, segment(at.view, view));
          frames.push(place);
          body.push(note("other frame at " + place));
        } else if (tag === "embed" && Element.prototype.hasAttribute.call(el, "src")) {
          seen.embed++;
          body.push(note("embed not read"));
        }
      }
      if (tag === "template" && dom(el, "content")) body.push({...at, raw:false, node:dom(dom(el, "content"), "firstChild")});
      const first = dom(el, "firstChild");
      if (first) body.push({...at, raw:RAW.includes(tag), node:first});
      if (body.length || !VOID.includes(tag)) body.push("</" + name + ">");
      todo.push(...body.reverse());
    }
    enter(document, window, placeOf(window));
    for (let steps = 1; todo.length && !seen.size_limit; steps++) {
      if (steps % 512 === 0 && performance.now() > end) { seen.time_limit = 1; break; }
      const at = todo.pop();
      if (typeof at === "string") { put(at); continue; }
      if (at.inner) { enter(at.inner, at.view, at.place); continue; }
      const {node} = at;
      if (!node) continue;
      todo.push({...at, node:dom(node, "nextSibling")});
      if (node === globalThis.trustyOverlay?.host) continue; // This extension's own banner (#12983).
      const type = dom(node, "nodeType");
      if (type === 1) element(node, at);
      else if (type === 3) put(at.raw ? dom(node, "data") : escaped(dom(node, "data")));
      else if (type === 4) put("<![CDATA[" + dom(node, "data") + "]]>");
      else if (type === 7) put("<?" + dom(node, "target") + " " + dom(node, "data") + "?>");
      else if (type === 8) put("<!--" + dom(node, "data") + "-->");
      else if (type === 10) {
        const open = dom(node, "publicId"), system = dom(node, "systemId");
        put("<!DOCTYPE " + dom(node, "name") + (open ? ' PUBLIC "' + open + '"' : system ? " SYSTEM" : "")
          + (system ? ' "' + system + '"' : "") + ">");
      }
    }
    if (seen.size_limit || seen.time_limit) out.push(note("cut"));
    // Half of a surrogate pair is no character, and no UTF-8 text can carry it.
    const html = out.join("").replace(/\p{Cs}/gu, () => { seen.replaced_characters++; return "\ufffd"; });
    return {origin:location.origin, place:placeOf(window), html, seen, frames};
  }

  // The whole read, over all documents, in characters: a large page is about 1 to 3 million.
  const TOTAL = 4000000;
  // A read must answer inside the broker's 8 s PAGE_WAIT, after up to 3 s for a page that still loads.
  const READ_MS = 6000;
  // As long as an unused lease stands (leases.rs TTL).
  const KEEP_MS = 60000;
  // Bytes of `html` in a reply when `<` is written as `\u003c`, which the 1 MiB native frame must hold with the rest.
  const FRAME = 900000;
  const KINDS = ["frame","embed","closed_shadow","still_loading","size_limit","time_limit","replaced_characters"];
  const CURSOR = /^[0-9a-f]{32}\.[0-9]{1,7}$/;
  const ENDED = "DomReadEnded";
  const NEXT = "Call page_dom without a cursor to read the page again from the start";
  const random = bytes => [...crypto.getRandomValues(new Uint8Array(bytes))].map(b => b.toString(16).padStart(2, "0")).join("");

  // Where the page that starts at `from` ends. Counted is its size as ASCII JSON, so a page of any script fits.
  // Never inside a surrogate pair. Test: `the pages join to the whole markup and each fits its size`.
  function pageEnd(html, from, max) {
    let size = 0, frame = 0, at = from;
    while (at < html.length) {
      const code = html.codePointAt(at), units = code > 0xffff ? 2 : 1;
      const cost = code === 34 || code === 92 || (code >= 8 && code <= 13 && code !== 11) ? 2
        : code < 32 || code > 126 ? 6 * units : 1;
      size += cost;
      frame += code === 60 ? 6 : cost;
      if (size > max || frame > FRAME) break;
      at += units;
    }
    return at;
  }

  // How many of the frames in `places`, which no document could enter, are not among the documents `read`.
  // Frames in shadow trees share the place "?". Below one it is not known which document a read one is in, so such a
  // frame counts as missing: the count can be too high, never too low.
  function unread(places, read) {
    const got = new Map();
    for (const place of read) got.set(place, (got.get(place) ?? 0) + 1);
    return places.filter(place => {
      const count = got.get(place) ?? 0;
      if (!count || place.split("/").slice(0, -1).includes("?")) return true;
      got.set(place, count - 1);
      return false;
    }).length;
  }

  // `reads`: tab -> the read under way or the snapshot. Work finds out that it was dropped by not being there.
  const reads = new Map();
  function drop(tab) {
    clearTimeout(reads.get(tab)?.timer);
    reads.delete(tab);
  }
  const keep = (tab, read) => {
    clearTimeout(read.timer);
    read.timer = setTimeout(() => { if (reads.get(tab) === read) drop(tab); }, KEEP_MS);
  };

  function worker({refuse, framesOf, landed}) {
    const changed = tab => refuse("DocumentChanged", {tab});
    const ended = tab => refuse(ENDED, {tab, next:NEXT});
    const inject = async (tab, document, args) => {
      const [hit] = await chrome.scripting.executeScript({target:{tabId:tab, documentIds:[document]}, func:pageDom, args});
      return hit?.documentId === document && typeof hit.result?.html === "string" ? hit.result
        : hit?.result?.error ? hit.result : null;
    };
    // null when `work` fails or does not end by `end`.
    const byThen = async (work, end) => {
      let timer;
      const late = new Promise(done => { timer = setTimeout(() => done(null), Math.max(0, end - Date.now())); });
      try { return await Promise.race([work, late]); } catch { return null; } finally { clearTimeout(timer); }
    };

    async function snapshot(req) {
      const end = Date.now() + READ_MS, {tab, pin, grant} = req;
      drop(tab);
      const read = {grant, document:pin.document, url:pin.url, offsets:new Set([0])};
      reads.set(tab, read);
      try {
        await landed(tab);
        const plan = await framesOf(tab);
        if (plan?.top.documentId !== pin.document) throw changed(tab);
        const mark = random(5), ms = () => Math.max(250, end - Date.now());
        const top = await inject(tab, pin.document, [pin.url, mark, TOTAL, ms()]);
        if (top?.error) throw changed(tab);
        if (!top) throw refuse("BrowserDisconnected", {reason:"worker_exception", site:"page_dom"});
        const docs = [top], parts = [top.html], denied = [...plan.denied];
        const frames = [{id:0, origin:top.origin, url:String(plan.top.result.url ?? "").slice(0, 2048), document:pin.document}];
        let room = TOTAL - top.html.length, short = 0;
        for (const {id, origin, url, document} of plan.frames) {
          if (room <= 0) { short = 1; continue; }
          const got = await byThen(inject(tab, document, [null, mark, room, ms()]), end);
          // A frame that went to another page, or gives no answer. Its place counts as missing too.
          if (!got?.html || got.origin !== origin) {
            if (!denied.some(d => d.origin === origin)) denied.push({origin, reason:"navigated"});
            continue;
          }
          docs.push(got);
          frames.push({id, origin, url, document});
          parts.push(`<!--${mark} frame ${id} at ${got.place}-->`, got.html, `<!--${mark} end-->`);
          room -= got.html.length;
        }
        const counts = {frame:unread(docs.flatMap(d => d.frames), docs.slice(1).map(d => d.place))};
        for (const {seen} of docs) for (const kind of Object.keys(seen)) counts[kind] = (counts[kind] ?? 0) + seen[kind];
        counts.size_limit += short;
        Object.assign(read, {id:random(16), html:parts.join(""), mark, origin:top.origin, frames, denied:denied.slice(0, 20),
          missing:KINDS.filter(kind => counts[kind] > 0).map(kind => ({kind, count:counts[kind]}))});
      } catch (error) {
        if (reads.get(tab) === read) drop(tab);
        throw error;
      }
      if (reads.get(tab) !== read) throw ended(tab); // Dropped while it was made.
      return read;
    }

    // Why: a page of a read must come from the document, the address and the moment of the first one.
    // What: without a cursor reads the page anew; with one, gives the next part of that read, or DomReadEnded when
    //   it is gone or is not this grant's. pages_pin.js checks document and address around every call, and any
    //   refusal drops the read.
    // Test: `a change under the same address is in no later page`, `a cursor of another read, grant or page is refused`.
    async function dom(req) {
      if (!req.pin) throw refuse("AttachedPageOnly", {tab:req.tab});
      let read, from = 0;
      if (req.cursor === null) read = await snapshot(req);
      else {
        const [id, at] = req.cursor.split(".");
        read = reads.get(req.tab);
        from = Number(at);
        if (!read?.html || read.id !== id || read.grant !== req.grant || read.document !== req.pin.document
          || read.url !== req.pin.url || !read.offsets.has(from)) throw ended(req.tab);
      }
      keep(req.tab, read);
      const to = pageEnd(read.html, from, req.max_chars), last = to >= read.html.length;
      read.offsets.add(to);
      return {document:read.document, origin:read.origin, html:read.html.slice(from, to), marker:read.mark, offset:from,
        total:read.html.length, next_cursor:last ? null : read.id + "." + to, missing:read.missing,
        frames:read.frames, denied_frames:read.denied};
    }
    return dom;
  }
  return {pageDom, pageEnd, unread, worker,
    spec:{cursor:v => v === null || (typeof v === "string" && CURSOR.test(v)),
      max_chars:v => Number.isInteger(v) && v >= 1000 && v <= 250000},
    cancelTab:drop,
    cancelGrant(grant) { for (const [tab, read] of [...reads]) if (read.grant === grant) drop(tab); },
    cancelAll() { for (const tab of [...reads.keys()]) drop(tab); }};
})();
