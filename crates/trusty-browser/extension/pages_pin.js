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

  // Why: CDP input goes to whatever the tab shows when the event arrives, a moment after the worker's last check.
  // What: with `url`, checks the address and that `point` is not in a frame of another site, whose document this one
  //   cannot watch; then listens first in the capture phase, in this window and every same-origin frame. A trusted pointer or
  //   mouse event on another address is stopped before the page's elements get it. The agent's own marks, with the
  //   user's Cancel, are left alone. With `url` null it ends and tells what passed and what was stopped. It ends by
  //   itself after 6 s. Self-contained for injection.
  // Test: `a route change just before the trusted press stops the click` in tests/extension/test_attached_page.mjs.
  function pageGuard(url, point) {
    const KEY = "__trustyPinGuard", last = globalThis[KEY];
    if (url === null) {
      last?.end();
      delete globalThis[KEY];
      return last ? {ok:true, passed:last.passed, stopped:last.stopped} : {ok:false};
    }
    last?.end();
    if (location.href !== url) return {error:"DocumentChanged"};
    const atPoint = (root, x, y) => {
      const own = globalThis.trustyOverlay;
      return typeof own?.at === "function" ? own.at(root, x, y) : root?.elementFromPoint?.(x, y);
    };
    let {x, y} = point, hit = atPoint(document, x, y);
    for (let depth = 0; hit && depth < 32; depth++) {
      const inner = atPoint(hit.shadowRoot, x, y);
      if (inner && inner !== hit) { hit = inner; continue; }
      if (!("contentWindow" in hit)) break;
      let doc = null;
      try { doc = hit.contentDocument; } catch { /* another site */ }
      if (!doc) return {error:"FrameUnreachable"};
      const at = hit.getBoundingClientRect(), css = hit.ownerDocument.defaultView.getComputedStyle(hit);
      x -= at.left + hit.clientLeft + parseFloat(css.paddingLeft);
      y -= at.top + hit.clientTop + parseFloat(css.paddingTop);
      hit = atPoint(doc, x, y);
    }
    const TYPES = ["pointerdown","mousedown","pointerup","mouseup","click","dblclick","auxclick"], views = [];
    const reach = view => {
      try { if (!view.document) return; } catch { return; }
      views.push(view);
      for (let i = 0; i < view.length; i++) reach(view[i]);
    };
    reach(window);
    const state = {passed:0, stopped:0, end() {
      clearTimeout(timer);
      for (const view of views) for (const type of TYPES) {
        try { view.removeEventListener(type, watch, true); } catch { /* The frame is gone. */ }
      }
    }};
    const watch = event => {
      if (!event.isTrusted || (event.target && event.target === globalThis.trustyOverlay?.host)) return;
      if (location.href === url) { state.passed++; return; }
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

    // Runs a trusted click `work` at `point` with the in-page guard. `pressed()` says whether the press was sent.
    async function guarded(req, point, work, pressed) {
      const set = await inPage(req, pageGuard, [req.pin.url, {x:point.x, y:point.y}]);
      if (set?.result?.error === "FrameUnreachable") throw refused(req, "cross_origin_frame");
      if (set?.documentId !== req.pin.document || set.result?.ok !== true) throw changed(req);
      let error = null;
      try { await work(); } catch (thrown) { error = thrown; }
      const seen = (await inPage(req, pageGuard, [null, null]))?.result;
      // A guard that went with its document cannot tell; then the press that was sent counts.
      const began = seen?.ok === true ? seen.passed > 0 : pressed();
      const moved = error?.message === CHANGED || (!error && seen?.stopped > 0);
      if (moved) throw began ? unknown("page_moved", "act.guard") : changed(req);
      if (error) throw error;
    }
    return {admit, held, during, guarded, changed};
  }
  return {pagePin, pageGuard, OPS:[...READS, ...ACTS], worker};
})();
