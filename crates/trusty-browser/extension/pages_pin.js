// #14813: page commands fixed to the page the owner attached to an Architect panel message.
// Why: such a lease names one tab, one document and one address. A single-page site changes the address without a new
//   document, so the document check every command has is not enough, and a check in the worker alone leaves time for
//   the page to change before the command runs.
// What: a command may carry `pin` {document, url}. `admit` accepts it on the ops of OPS only and refuses what leaves
//   the page. `during` checks document and address before the banner is drawn; the injected functions compare the address
//   themselves in the same task as the action; `guarded` does so for the trusted click's input events, inside the page;
//   and a read or capture is thrown away when the page changed while it ran. A changed page is DocumentChanged when
//   nothing ran, and OutcomeUnknown `page_moved` when an action had begun. Top-level code touches no `chrome` API.
// Test: tests/js/pages_pin.test.mjs; real Chromium in tests/extension/test_attached_page.mjs.
globalThis.TrustyPin = (() => {
  // Injected into the tab's top document. The address itself never goes back to the worker.
  function pagePin(url) { return {ok:location.href === url}; }

  // Why: CDP input goes to whatever the tab shows when the event arrives, a moment after the worker's last check. The
  //   owner uses the same tab meanwhile, and the user's Cancel must never wait.
  // What: with `url`, checks the address and that `point` is not in a frame of another site, whose document this one
  //   cannot watch; then listens first in the capture phase, in this window and every same-origin frame. A trusted pointer
  //   or mouse event at `point`, which each frame has in its own coordinates, is taken for the agent's: on another address
  //   it is stopped before the page's elements get it. Every other event is the owner's and passes, and so does a press on
  //   the Cancel of our marks, wherever they are. In a frame that is turned, skewed or mirrored the point cannot be
  //   placed; there every trusted event is taken for the agent's while the point hits the frame. With `url`
  //   null it ends and tells what passed, what was stopped, and with `late` that the first event it stopped was no press. It ends by itself after 6 s. Self-contained for injection.
  // Test: tests/extension/test_attached_page.mjs `a route change just before the trusted press stops the click`;
  //   tests/extension/test_attached_guard.mjs.
  function pageGuard(url, point) {
    // A page's element ids are names of the window too, so our own globals count only when they are set.
    const ours = key => Object.hasOwn(globalThis, key) ? globalThis[key] : undefined;
    const KEY = "__trustyPinGuard", last = ours(KEY);
    if (url === null) {
      last?.end();
      delete globalThis[KEY];
      return last ? {ok:true, passed:last.passed, stopped:last.stopped, late:last.late} : {ok:false};
    }
    last?.end();
    if (location.href !== url) return {error:"DocumentChanged"};
    // Why: a form answers for a DOM property with its field of that name, so a page could hide what turns a frame.
    // What: reads the property `key` of `node`, any element, as `type` defines it. Frames, slots, shadow roots, windows
    //   and, in an extension's world, documents have no such names.
    // Test: tests/extension/test_attached_guard.mjs `a form field cannot hide a turned frame: parentElement`.
    const read = (type, key, node) => Reflect.get(type.prototype, key, node);
    const atPoint = (root, x, y) => {
      const own = ours("trustyOverlay");
      return typeof own?.at === "function" ? own.at(root, x, y) : root?.elementFromPoint?.(x, y);
    };
    // A point of the document around `frame` in the frame's own viewport; a scaled frame has larger or smaller pixels.
    const inside = (frame, {x, y, near}) => {
      const at = frame.getBoundingClientRect(), css = frame.ownerDocument.defaultView.getComputedStyle(frame);
      const scale = (shown, laid) => shown > 0 && laid > 0 ? shown / laid : 1;
      const sx = scale(at.width, frame.offsetWidth), sy = scale(at.height, frame.offsetHeight);
      return {x:(x - at.left) / sx - frame.clientLeft - parseFloat(css.paddingLeft),
        y:(y - at.top) / sy - frame.clientTop - parseFloat(css.paddingTop), near:near / Math.min(sx, sy, 1)};
    };
    // Why: a frame's box has the same edges for a turned, a mirrored and a plain frame, so `inside` is right only when
    //   nothing around the frame turns, skews or mirrors it.
    // What: goes up what the frame is drawn in: parents, slots and shadow hosts, closed ones too. SVG counts as turned,
    //   since its animations are in no computed style.
    // Test: tests/extension/test_attached_guard.mjs `a frame, ancestor: the click is ok on the attached address and
    //   stopped on another` and its siblings.
    const rootOf = el => {
      try { return globalThis.chrome.dom.openOrClosedShadowRoot(el); } catch { return el ? read(Element, "shadowRoot", el) : null; }
    };
    const parentOf = el => read(Node, "parentElement", el);
    const slotOf = el => read(Element, "assignedSlot", el)
      ?? [...rootOf(parentOf(el))?.querySelectorAll("slot") ?? []].find(slot => slot.assignedNodes?.().includes(el));
    const upright = frame => {
      let steps = 0;
      for (let el = frame; el; el = slotOf(el) ?? parentOf(el) ?? Node.prototype.getRootNode.call(el).host) {
        if (++steps > 4096 || read(Element, "namespaceURI", el) !== "http://www.w3.org/1999/xhtml") return false;
        if (read(Element, "localName", el) === "details") {
          const box = getComputedStyle(el, "::details-content");
          if (["transform","rotate","scale","offsetPath"].some(key => box[key] !== "none")) return false;
        }
        const {transform, rotate, scale, offsetPath} = getComputedStyle(el);
        if (rotate !== "none" || offsetPath !== "none") return false;
        if (scale !== "none" && !scale.split(" ").every(n => parseFloat(n) > 0)) return false;
        if (transform === "none") continue;
        const [a, b, c, d] = transform.startsWith("matrix(") ? transform.slice(7).split(",").map(parseFloat) : [];
        if (!(a > 0 && d > 0 && Math.abs(b) < 1e-4 && Math.abs(c) < 1e-4)) return false;
      }
      return true;
    };
    // `point` as `view` has it now, so a frame that moved or came to lie there counts too; null once it left the page.
    //   `unsure` when the point hits a turned frame, or a frame in one: it can be anywhere in there. It stays so when the
    //   press moves the frame away.
    //   Chrome counts an input point from the corner of what a pinch-zoomed page shows.
    const turned = new Set();
    const pointIn = view => {
      const shown = globalThis.visualViewport;
      if (view === window) return {x:point.x + (shown?.offsetLeft ?? 0), y:point.y + (shown?.offsetTop ?? 0), near:2};
      const frame = view.frameElement, outer = frame?.ownerDocument.defaultView;
      const at = outer ? pointIn(outer) : null;
      if (!at || at.unsure) return at;
      if (upright(frame)) return inside(frame, at);
      const n = at.near, around = [[0, 0], [n, 0], [-n, 0], [0, n], [0, -n]];
      if (around.some(([x, y]) => atPoint(frame.getRootNode(), at.x + x, at.y + y) === frame)) turned.add(view);
      return turned.has(view) ? {unsure:true} : null;
    };
    // The interface of the frame element `el`, undefined for any other element.
    const FRAMES = new Map([["iframe", HTMLIFrameElement], ["frame", HTMLFrameElement], ["object", HTMLObjectElement]]);
    const frameType = el => read(Element, "namespaceURI", el) === "http://www.w3.org/1999/xhtml"
      ? FRAMES.get(read(Element, "localName", el)) : undefined;
    // Whether a frame of another site is anywhere under `doc`, in frames and shadow roots too. An `embed` or `fencedframe`
    //   does not tell what it shows, so it counts as one. A list and no recursion, which a deep page could overflow.
    const foreign = doc => {
      const trees = [doc];
      for (const tree of trees) for (const el of tree.querySelectorAll("*")) {
        if (["embed","fencedframe"].includes(read(Element, "localName", el))) return true;
        const type = frameType(el), root = rootOf(el);
        if (type && read(type, "contentWindow", el)) {
          const inner = read(type, "contentDocument", el);
          if (!inner) return true;
          trees.push(inner);
        }
        if (root) trees.push(root);
      }
      return false;
    };
    let at = pointIn(window), hit = atPoint(document, at.x, at.y);
    for (let depth = 0; hit; depth++) {
      if (depth === 32) return {error:"FrameUnreachable"}; // Not at the end yet, so what is there is unknown.
      const inner = atPoint(rootOf(hit), at.x, at.y);
      if (inner && inner !== hit) { hit = inner; continue; }
      const type = frameType(hit);
      if (!type) break;
      const doc = read(type, "contentDocument", hit); // null for another site
      // In a turned frame the point cannot be placed, so a frame of another site anywhere in it refuses the click.
      if (!doc || (!upright(hit) && foreign(doc))) return {error:"FrameUnreachable"};
      at = inside(hit, at);
      hit = atPoint(doc, at.x, at.y);
    }
    const TYPES = ["pointerdown","mousedown","pointerup","mouseup","click","dblclick","auxclick"], views = [];
    const reach = view => {
      try { if (!view.document) return; } catch { return; }
      views.push(view);
      for (let i = 0; i < view.length; i++) reach(view[i]);
      hidden(view.document);
    };
    // A window does not list the frames in its shadow roots.
    const hidden = tree => {
      for (const el of tree.querySelectorAll("*")) {
        const root = rootOf(el);
        if (!root) continue;
        for (const frame of root.querySelectorAll("iframe,frame,object")) if (frame.contentWindow) reach(frame.contentWindow);
        hidden(root);
      }
    };
    reach(window);
    const state = {passed:0, stopped:0, late:false, end() {
      clearTimeout(timer);
      for (const view of views) for (const type of TYPES) {
        try { view.removeEventListener(type, watch, true); } catch { /* The frame is gone. */ }
      }
    }};
    // With the marks in a shadow root of the page the event's target is an element around that root (indicator_content.js `met`).
    const onCancel = event => {
      const host = ours("trustyOverlay")?.host;
      if (!host || event.currentTarget !== window) return false;
      const root = host.getRootNode();
      return event.target === host || (root !== document && root.elementFromPoint?.(event.clientX, event.clientY) === host);
    };
    let clicked = false; // The click of the last press arrived.
    const watch = event => {
      if (!event.isTrusted || onCancel(event)) return;
      const at = pointIn(event.currentTarget);
      if (!at || (!at.unsure && (Math.abs(event.clientX - at.x) > at.near || Math.abs(event.clientY - at.y) > at.near))) return;
      if (event.type.endsWith("down")) clicked = false;
      if (location.href === url) { state.passed++; clicked ||= event.type === "click"; return; }
      if (clicked && event.type === "click") return; // Chrome's click on the control of the label that was clicked.
      if (!state.stopped && !event.type.endsWith("down")) state.late = true;
      event.preventDefault();
      event.stopImmediatePropagation();
      state.stopped++;
    };
    const timer = setTimeout(() => state.end(), 6000);
    for (const view of views) for (const type of TYPES) view.addEventListener(type, watch, {capture:true, passive:false});
    globalThis[KEY] = state;
    return {ok:true};
  }

  // The ops a pinned command may be. READS change nothing, so their result can be thrown away afterwards.
  const READS = ["page_tab","page_read","page_find","page_screenshot","page_timing","page_capture_network",
    "page_capture_fetch","page_console_read"];
  const ACTS = ["page_click","page_hover","page_type","page_replace_text","page_press","page_scroll","page_select",
    "page_upload","page_drag","page_click_at","page_type_at"];
  // Refusals of an action after which nothing ran; a changed page explains them better.
  const NOTHING_RAN = ["PermissionNeeded","StaleElement","StaleCapture","Obscured","NotEditable","NotSelectable",
    "NoSuchOption","NotDraggable","TextNotFound"];
  const NOT_ALLOWED = "NotAllowedOnAttachedPage", CHANGED = "DocumentChanged";
  const OUTSIDE = /^[0-9]{1,9}:/; // A ref of a cross-origin child frame.

  // `granted` answers whether Chrome lets us into an origin; `stop(req)` ends a capture that still runs.
  function worker({refuse, unknown, granted, accessNext, stop}) {
    const changed = req => refuse(CHANGED, {tab:req.tab});
    const refused = (req, cause) => refuse(NOT_ALLOWED, {tab:req.tab, cause});

    // What: checks the pin's shape and that this op, with these arguments, stays in the page. A reload leaves it, and a
    //   frame of another site is another document. Test: `every op without a pin rule refuses a pin`.
    function admit(req) {
      const {pin} = req;
      if (pin === null || typeof pin !== "object" || Object.keys(pin).length !== 2 || typeof pin.document !== "string"
        || !pin.document || typeof pin.url !== "string" || !pin.url || pin.url.length > 8192) throw refuse("InvalidRequest");
      if (!READS.includes(req.op) && !ACTS.includes(req.op)) throw refused(req, "op");
      if (Object.hasOwn(req, "document") && req.document !== pin.document) throw refuse("InvalidRequest");
      if (req.reload === true) throw refused(req, "reload");
      if (["ref","scope_ref","within_ref"].some(key => OUTSIDE.test(req[key] ?? ""))) throw refused(req, "cross_origin_frame");
    }

    async function inPage(req, func, args) {
      try {
        const [hit] = await chrome.scripting.executeScript({target:{tabId:req.tab, frameIds:[0]}, func, args});
        return hit ?? null;
      } catch { return null; }
    }
    // Throws unless the tab shows the pinned document at the pinned address now. A page that cannot be asked although
    //   Chrome still lets us into the pinned site is another page.
    async function held(req) {
      const hit = await inPage(req, pagePin, [req.pin.url]);
      if (hit?.documentId === req.pin.document && hit.result?.ok === true) return;
      try { await chrome.tabs.get(req.tab); } catch { throw refuse("TabNotFound", {tab:req.tab}); }
      if (hit === null && !await granted(new URL(req.pin.url).origin)) {
        throw refuse("PermissionNeeded", {tab:req.tab, next:accessNext});
      }
      throw changed(req);
    }

    // Why: a page can go to another address and back while a capture runs, which a check at each end does not see.
    // What: runs `work` between two checks for a read, and watches the tab's address in between; a move ends the
    //   capture at once and its result is dropped. An action is checked where it runs, so what follows it is its effect.
    // Test: `a capture that saw another route is thrown away, also after the page came back`.
    async function during(req, work) {
      const read = READS.includes(req.op);
      let moved = false, lose;
      const over = new Promise((_, no) => { lose = no; });
      over.catch(() => {});
      const drop = () => { if (req.op !== "page_tab") Promise.resolve().then(() => stop(req)).catch(() => {}); };
      const listener = (id, info) => {
        if (id !== req.tab || info.url === undefined || info.url === req.pin.url) return;
        moved = true;
        lose(changed(req));
      };
      chrome.tabs.onUpdated.addListener(listener);
      try {
        await held(req);
        if (!read) {
          try { return await work(); } catch (error) {
            if (NOTHING_RAN.includes(error?.message)) await held(req);
            throw error;
          }
        }
        try {
          const result = await Promise.race([work(), over]);
          await held(req);
          if (moved) throw changed(req);
          return result;
        } catch (error) {
          drop();
          if (["UserCancelled","OutcomeUnknown",CHANGED].includes(error?.message)) throw error;
          await held(req);
          throw error;
        }
      } finally { chrome.tabs.onUpdated.removeListener(listener); }
    }

    // Why: a press can reach a frame the page made after the guard was set, or a document that came in the same moment.
    // What: runs a trusted click `work` at `point` with the in-page guard. `pressed()` says whether the press was sent.
    //   Only a press that was not sent, or that the guard itself stopped, answers DocumentChanged; one the guard did not
    //   see is `page_moved`, also when the address is still the attached one.
    // Test: tests/js/pages_pin.test.mjs `a press the guard did not see is an unknown outcome`; real Chromium:
    //   tests/extension/test_attached_guard.mjs `a press that lands in a frame made after the guard is an unknown outcome`.
    async function guarded(req, point, work, pressed) {
      const set = await inPage(req, pageGuard, [req.pin.url, {x:point.x, y:point.y}]);
      if (set?.result?.error === "FrameUnreachable") throw refused(req, "cross_origin_frame");
      if (set?.documentId !== req.pin.document || set.result?.ok !== true) throw changed(req);
      let error = null;
      try { await work(); } catch (thrown) { error = thrown; }
      const seen = (await inPage(req, pageGuard, [null, null]))?.result;
      const told = seen?.ok === true; // A guard that went with its document cannot tell; then the press that was sent counts.
      const unseen = told && pressed() && seen.passed === 0 && seen.stopped === 0;
      const began = told ? unseen || seen.passed > 0 || seen.late === true : pressed();
      const moved = error?.message === CHANGED || (!error && seen?.stopped > 0)
        || (unseen && !["OutcomeUnknown","UserCancelled"].includes(error?.message));
      if (moved) throw began ? unknown("page_moved", "act.guard") : changed(req);
      if (error) throw error;
    }
    return {admit, held, during, guarded, changed};
  }
  return {pagePin, pageGuard, OPS:[...READS, ...ACTS], worker};
})();
