// Actions inside cross-origin child frames (#11808, docs/activation-codes.md "Cross-origin child frames").
// pages.js loads this file (importScripts in the worker; a vm source in tests). Top-level code touches no
// `chrome` API. The `page*` functions are injected by chrome.scripting.executeScript, so each one is
// self-contained: Chrome serializes the function source and runs it in the frame's isolated world.
globalThis.TrustyFrameActs = (() => {
  // Why: a trusted click is aimed from geometry, and a page can move, cover or transform its frames, so the
  //   child document must confirm the click really reached the target (#11808 review).
  // What: resolves `ref` (StaleElement when it changed) and installs isolated-world capture listeners on the
  //   element's own window for trusted pointerdown, mousedown and click events whose path includes the
  //   element; pageWitnessed reads and removes them. Reads no page content.
  // Test: tests/extension/test_frames_uat.py `test_click_in_a_granted_child_frame_lands_trusted`,
  //   `test_click_is_not_redirected_by_a_page_relaying_messages`.
  function pageWitness(ref, nonce) {
    const el = globalThis.__trustyBrowserRefs?.resolve?.(ref);
    if (!el) return {error:"StaleElement"};
    const view = el.ownerDocument.defaultView, seen = {hit:false};
    const listen = event => { if (event.isTrusted && event.composedPath().includes(el)) seen.hit = true; };
    for (const type of ["pointerdown", "mousedown", "click"]) view.addEventListener(type, listen, true);
    (globalThis.__trustyWitness ??= new Map()).set(nonce, {view, seen, listen});
    return {ok:true};
  }
  // Why: a click the child never saw can reach the top document instead, the owner <iframe> element or what
  //   lies under it, and the refusal must say so (#12255).
  // What: isolated-world capture listeners on the top window for trusted pointerdown, mousedown and click;
  //   `landed` is "owner" when the event targets an <iframe>/<frame> element, else "top". Reads no page content.
  // Test: tests/extension/test_frames_uat.py `test_click_the_child_misses_names_where_it_landed`,
  //   tests/extension/test_frames.mjs `a click the child missed names where it landed`.
  function pageWitnessTop(nonce) {
    const seen = {hit:false, landed:null};
    const listen = event => {
      if (!event.isTrusted || seen.landed === "owner") return;
      const name = event.composedPath()[0]?.nodeName;
      seen.landed = name === "IFRAME" || name === "FRAME" ? "owner" : "top";
    };
    for (const type of ["pointerdown", "mousedown", "click"]) addEventListener(type, listen, true);
    (globalThis.__trustyWitness ??= new Map()).set(nonce, {view:globalThis, seen, listen});
    return {ok:true};
  }
  function pageWitnessed(nonce) {
    const entry = globalThis.__trustyWitness?.get(nonce);
    if (!entry) return {ok:true, hit:false, landed:null};
    globalThis.__trustyWitness.delete(nonce);
    for (const type of ["pointerdown", "mousedown", "click"]) entry.view.removeEventListener(type, entry.listen, true);
    return {ok:true, hit:entry.seen.hit, landed:entry.seen.landed ?? null};
  }
  // #12255: the browser routes input to an out-of-process child by the last frame the child drew, so a cold
  //   child must draw before it is clicked. Resolves {drawn:true} after two of the child's own animation
  //   frames, or {drawn:false} after `bound` ms. Test: test_frames.mjs `a click waits for the child to draw`.
  function pageSettle(bound) {
    return new Promise(done => {
      const timer = setTimeout(() => done({ok:true, drawn:false}), bound);
      requestAnimationFrame(() => requestAnimationFrame(() => { clearTimeout(timer); done({ok:true, drawn:true}); }));
    });
  }

  // #11808: the frame-scoped ref grammar a read hands out (pages.js FRAME_REF).
  const FRAME_REF = /^([0-9]{1,9}):([0-9]{1,9}\.[0-9]{1,6})$/;
  const bare = url => String(url ?? "").split("#")[0];
  // Resolves after two drawn frames, or after 200 ms where the tab draws none.
  const SETTLE = "new Promise(done => { requestAnimationFrame(() => requestAnimationFrame(done)); " +
    "setTimeout(done, 200); })";
  // #12255: the longest wait for a child's own drawn frames; act() bounds the whole click at 5 s.
  const CHILD_DRAW_MS = 1000;
  // The <iframe>/<frame> owners the top debugger session sees: the top document and same-process documents.
  function owners(node, out = []) {
    if ((node?.nodeName === "IFRAME" || node?.nodeName === "FRAME") && typeof node.frameId === "string") {
      out.push({node:node.backendNodeId, frame:node.frameId});
    }
    for (const child of [...(node?.children ?? []), ...(node?.shadowRoots ?? [])]) owners(child, out);
    if (node?.contentDocument) owners(node.contentDocument, out);
    return out;
  }
  function urls(tree, out = new Map()) {
    if (tree?.frame) out.set(tree.frame.id, tree.frame.url);
    for (const child of tree?.childFrames ?? []) urls(child, out);
    return out;
  }

  // Why: a frame cannot tell that its page hides it, nor a page that a frame inside it was never read (#14810).
  // What: from the pageFrames `hits` and those of the documents to read (`read`): `state(id)` is "shown", "hidden" or
  //   "unplaced" for frame `id`, and `unread` counts the shown frames and objects of `read` that no read enters, less
  //   those whose origin is in `denied`. #14812: a frame is placed by its position under each window above it, never
  //   by its origin. Frames in the shadow trees of one document share the place "?", so there a frame is shown or
  //   hidden only when all it could be are. "unplaced" is every other case, a missing record included. `rivals(id)` is
  //   the place of frame `id` and how many frames the page shows there, or null without a record.
  // Test: tests/js/text_omitted.test.mjs `a frame's text is asked for only when every frame it can be is shown`.
  function textGaps(hits, read, denied) {
    const records = new Map(), landed = new Map();
    for (const hit of hits) {
      const place = hit.result?.place;
      if (typeof place === "string") landed.set(place, (landed.get(place) ?? 0) + 1);
      for (const f of hit.result?.frames ?? []) records.set(f.place, [...records.get(f.place) ?? [], f]);
    }
    // False when a document above `place` was not looked into, so a record of `place` can be another document's.
    const complete = place => {
      const above = place.split("/").slice(0, -1).join("/");
      return !above || (landed.get(above) ?? 0) >= (records.get(above)?.length ?? 1);
    };
    const judge = place => {
      if (!complete(place)) return "unplaced";
      // A drawn document cannot be the one under display:none.
      const could = (records.get(place) ?? []).filter(f => f.boxed);
      if (!could.length) return records.has(place) ? "hidden" : "unplaced";
      return could.every(f => f.shown) ? "shown" : could.some(f => f.shown) ? "unplaced" : "hidden";
    };
    let unread = read.reduce((sum, hit) => sum + (hit.result.objects ?? 0), 0);
    const missed = new Map();
    for (const f of read.flatMap(hit => hit.result.frames ?? [])) {
      if (f.unread && !denied.has(f.origin)) missed.set(f.place, (missed.get(f.place) ?? 0) + 1);
    }
    for (const [place, count] of missed) {
      unread += Math.min(count, Math.max(0, records.get(place).length - (landed.get(place) ?? 0)));
    }
    const answer = id => hits.find(hit => hit.frameId === id)?.result ?? {};
    const rivals = id => {
      const {place} = answer(id);
      return records.has(place) && complete(place) ? {place, shown:records.get(place).filter(f => f.boxed && f.shown).length} : null;
    };
    return {unread, rivals, state(id) {
      const {place, drawn} = answer(id);
      if (drawn === false) return "hidden";
      if (!place) return "unplaced"; // "" is the top's own place.
      const steps = place.split("/"), states = steps.map((_, i) => judge(steps.slice(0, i + 1).join("/")));
      return ["hidden", "unplaced"].find(s => states.includes(s)) ?? "shown";
    }};
  }
  // Why: a frame that its place does not identify may still be on screen (#14812).
  // What: injected into that frame's isolated world. Answers true once Chrome reports the document visible to the user:
  //   IntersectionObserver's `isVisible` is true only when no frame above, style or overlay hides it. Anything else,
  //   such as a frame scrolled out of view, half transparent or covered, answers false after 400 ms. The page sees
  //   none of it.
  // Test: tests/extension/test_read_text_frames.py `test_only_shown_frames_in_shadow_trees_give_text`.
  function pageOnScreen() {
    return new Promise(done => {
      const watch = new IntersectionObserver(list => { if (list.some(e => e.isVisible === true)) end(true); },
        {trackVisibility:true, delay:100});
      const end = seen => { watch.disconnect(); done(seen); };
      watch.observe(document.documentElement);
      setTimeout(() => end(false), 400);
    });
  }
  // The longest start of `text`, shorter than it, that `fits` accepts; "" when none does (#14810).
  function longest(text, fits) {
    let low = 0, high = text.length - 1;
    while (low < high) {
      const middle = Math.ceil((low + high) / 2);
      if (fits(text.slice(0, middle))) low = middle; else high = middle - 1;
    }
    return text.slice(0, low);
  }
  // The `text_omitted` field of a read, summed by kind from the lists of its documents, or no field when all is zero.
  // `unread`, when given, replaces their unreadable_frame counts (#14810).
  function tally(lists, unread = null) {
    const text_omitted = ["closed_shadow", "hidden_frame", "unplaced_frame", "unreadable_frame"].map(kind => ({kind,
      count:kind === "unreadable_frame" && unread !== null ? unread :
        lists.flatMap(list => list ?? []).reduce((sum, e) => e.kind === kind ? sum + e.count : sum, 0)}))
      .filter(e => e.count > 0);
    return text_omitted.length ? {text_omitted} : {};
  }

  // Why: an action on a frame-scoped ref must run only in the child document a read reported, only while the
  //   lease's top document is current and the extension holds host permission for the child's own origin
  //   (#11808); it must never fall back to the top frame, and its refusals must name that child.
  // What: `of(req)` answers null for a top-document ref. For a frame ref it re-probes the top (DocumentChanged
  //   when it moved), looks up the child a read recorded under the same top document (StaleElement when none),
  //   re-checks the child origin's permission (PermissionNeeded naming the frame) and answers
  //   {id, childRef, document, origin}. `tag` adds `frame` to any later refusal. `lost` turns a failed injection
  //   into StaleElement (the child is gone; nothing ran) or OutcomeUnknown. `locate` maps a child point to
  //   top-frame CSS pixels through CDP: the one owner whose frame URL is the child's, (#12255) a child that has
  //   drawn two frames of its own, its transformed content quad once it holds still across drawn frames, and a
  //   CDP hit test; any doubt answers Obscured. `watch`/`witnessed` confirm a trusted pointer event reached the
  //   target in the child and (#12255) record whether the top document received it instead. Every
  //   OutcomeUnknown carries a distinct `reason` and `site`.
  // Test: tests/extension/test_frames.mjs `a granted child frame is typed into, submitted and read back`,
  //   `an action on a child origin without permission is refused and never reaches the top`,
  //   `a trusted click in a child frame lands at the top-frame point`,
  //   `a click is refused when the owner is ambiguous, covered or unconfirmed`,
  //   `a click waits for a scrolling owner to hold still`, `a click waits for the child to draw`,
  //   `a click the child missed names where it landed`, `click witnesses are removed on every exit path`.
  function worker({refuse, probe, granted, frameDocs, frameKey, pageProbe, accessNext}) {
    const named = frame => ({id:frame.id, origin:frame.origin});
    async function of(req) {
      const match = typeof req.ref === "string" ? FRAME_REF.exec(req.ref) : null;
      if (!match) return null;
      const now = await probe(req.tab);
      if (!now.access || now.document !== req.document) {
        throw refuse("DocumentChanged", {tab:req.tab, access:now.access, document:now.document});
      }
      const known = frameDocs.get(frameKey(req.tab, match[1]));
      if (!known || known.top !== req.document) throw refuse("StaleElement", {tab:req.tab});
      const frame = {id:Number(match[1]), childRef:match[2], document:known.document, origin:known.origin};
      if (!await granted(known.origin)) {
        // #12639: the same reload-and-Connect remedy as a top document without access.
        throw refuse("PermissionNeeded", {tab:req.tab, origin:known.origin, next:accessNext, frame:named(frame)});
      }
      return frame;
    }
    // #12255: each OutcomeUnknown names its own reason and site.
    const unknown = (reason, site) => refuse("OutcomeUnknown", {reason, site});
    // A refusal raised after the frame resolved names it; an unexpected exception is OutcomeUnknown.
    function tag(error, frame) {
      if (!frame) return error;
      if (!error?.fields) return refuse("OutcomeUnknown", {reason:"frame_exception", site:"frames.tag", frame:named(frame)});
      error.fields.frame = named(frame);
      return error;
    }
    async function lost(req, frame) {
      try {
        await chrome.scripting.executeScript({target:{tabId:req.tab, documentIds:[frame.document]}, func:pageProbe});
      } catch {
        frameDocs.delete(frameKey(req.tab, frame.id));
        return refuse("StaleElement", {tab:req.tab});
      }
      return unknown("child_injection_failed", "frames.lost");
    }
    // #12255: true once the child drew two frames of its own; a child gone meanwhile is `lost`.
    async function drawn(req, frame) {
      let hit;
      try {
        [hit] = await chrome.scripting.executeScript({target:{tabId:req.tab, documentIds:[frame.document]},
          func:pageSettle, args:[CHILD_DRAW_MS]});
      } catch { throw await lost(req, frame); }
      return hit?.result?.drawn === true;
    }
    async function locate(req, frame, point, cdp) {
      const blocked = () => refuse("Obscured", {tab:req.tab});
      const want = bare(point.url);
      if (!want || !(point.vw > 0) || !(point.vh > 0)) throw blocked();
      let found;
      try { found = owners((await cdp("DOM.getDocument", {depth:-1, pierce:true})).root); } catch { throw blocked(); }
      let known = new Map();
      try { known = urls((await cdp("Page.getFrameTree")).frameTree); } catch { /* OOPIF targets below. */ }
      // An out-of-process frame is its own debugger target whose id is its frame id; the CDP Target domain is
      //   closed to extensions, so chrome.debugger.getTargets lists them.
      try {
        for (const t of await chrome.debugger.getTargets()) {
          if (typeof t?.id === "string" && !known.has(t.id)) known.set(t.id, t.url);
        }
      } catch { /* Only same-process frames are known. */ }
      // Two owners with the child's URL cannot be told apart, so neither is clicked.
      const hits = found.filter(o => bare(known.get(o.frame)) === want);
      if (hits.length !== 1) throw blocked();
      const [owner] = hits;
      await cdp("DOM.scrollIntoViewIfNeeded", {backendNodeId:owner.node,
        rect:{x:point.x, y:point.y, width:1, height:1}}).catch(() => {});
      // #12255: layout alone is not enough; the child must have drawn, and the quad is read after it did.
      if (!await drawn(req, frame)) throw blocked();
      const quad = async () => {
        let content;
        try { content = (await cdp("DOM.getBoxModel", {backendNodeId:owner.node})).model.content; }
        catch { throw blocked(); }
        if (!Array.isArray(content) || content.length !== 8 || !content.every(Number.isFinite)) throw blocked();
        return content;
      };
      // #11808: the child's scrollIntoView scrolls the top asynchronously, and the browser routes input to the
      //   child by the last frame it drew, so the quad is aimed at only once it holds still across drawn frames.
      let q = await quad();
      for (let tries = 0; ; tries++) {
        await cdp("Runtime.evaluate", {expression:SETTLE, awaitPromise:true}).catch(() => {});
        const next = await quad();
        if (next.every((v, i) => v === q[i])) break;
        if (tries >= 8) throw blocked();
        q = next;
      }
      // A perspective transform leaves no parallelogram, and no affine map from the child's viewport.
      if (Math.abs(q[0] + q[4] - q[2] - q[6]) > 1 || Math.abs(q[1] + q[5] - q[3] - q[7]) > 1) throw blocked();
      const fx = point.x / point.vw, fy = point.y / point.vh;
      const x = Math.round(q[0] + (q[2] - q[0]) * fx + (q[6] - q[0]) * fy);
      const y = Math.round(q[1] + (q[3] - q[1]) * fx + (q[7] - q[1]) * fy);
      let at;
      try {
        at = await cdp("DOM.getNodeForLocation", {x, y, includeUserAgentShadowDOM:true, ignorePointerEventsNone:true});
      } catch { throw blocked(); }
      if (at?.backendNodeId !== owner.node && at?.frameId !== owner.frame) throw blocked();
      return {x, y};
    }
    // #12255: the top document is watched too, so a click the child missed says whether the top received it.
    //   `aborted()` true (act() already returned) installs nothing, or removes what it installed at once.
    async function watch(req, frame, aborted = () => false) {
      const late = () => unknown("watch_after_return", "frames.watch_late");
      if (aborted()) throw late();
      const nonce = {child:crypto.randomUUID(), top:crypto.randomUUID()};
      let hit;
      try {
        [hit] = await chrome.scripting.executeScript({target:{tabId:req.tab, documentIds:[frame.document]},
          func:pageWitness, args:[frame.childRef, nonce.child]});
      } catch { throw await lost(req, frame); }
      if (hit?.result?.error === "StaleElement") throw refuse("StaleElement", {tab:req.tab});
      if (hit?.result?.ok !== true) throw unknown("witness_not_installed", "frames.watch");
      let top = null;
      if (!aborted()) {
        try {
          [top] = await chrome.scripting.executeScript({target:{tabId:req.tab, documentIds:[req.document]},
            func:pageWitnessTop, args:[nonce.top]});
        } catch { top = null; }
      }
      const installed = top?.result?.ok === true && top.documentId === req.document;
      if (!installed || aborted()) {
        await witnessed(req, frame, nonce);
        throw installed || aborted() ? late() : unknown("top_witness_not_installed", "frames.watch_top");
      }
      return nonce;
    }
    // {hit, landed}: `hit` when the child saw the trusted click reach the target; `landed` is where the top
    //   document saw it ("owner", "top" or "none"), or "unknown" when the top could not be read.
    async function witnessed(req, frame, nonce) {
      const read = async (document, id) => {
        try {
          const [hit] = await chrome.scripting.executeScript({target:{tabId:req.tab, documentIds:[document]},
            func:pageWitnessed, args:[id]});
          return hit?.result?.ok === true ? hit.result : null;
        } catch { return null; }
      };
      const child = await read(frame.document, nonce.child), top = await read(req.document, nonce.top);
      return {hit:child?.hit === true, landed:top ? top.landed ?? "none" : "unknown"};
    }
    return {of, tag, lost, locate, watch, witnessed};
  }

  return {pageWitness, pageWitnessTop, pageWitnessed, pageSettle, pageOnScreen, FRAME_REF, textGaps, longest, tally, worker};
})();
