// Keep the indicator in the extension's isolated world and outside the site's stylesheet.
// #12983: the border carries a banner saying an agent is working here, inside a closed shadow root, so page CSS
//   and page script reach neither, and draws the agent's pointer at each click or type point. Only the banner's
//   Cancel button takes pointer events; every other click reaches the page.
// Test: tests/js/agent_marks.test.mjs `the content banner sits in a closed shadow root and only its button takes
//   pointer events`,
//   `the content pointer marks the point for a second and only under the shown claim`.
(() => {
  if (globalThis.trustyIndicatorInstalled) return;
  globalThis.trustyIndicatorInstalled = true;
  let active = null, press = null;
  const LINE = {width:400, height:16}; // #12983: the banner's line in CSS pixels, whatever it says; see `write`.
  const LOOK_MS = 250, LOOK_REST = 16; // #12983: see `guard`.
  const POINT_MS = 1000; // #12983: how long the pointer stays at a click or type point.
  const PRESS_MS = 5000, RELEASE_MS = 500; // #12983: see `begin`.
  function clear() {
    if (!active) return;
    clearTimeout(active.timer);
    clearInterval(active.look);
    active.element.remove();
    globalThis.trustyOverlay = null;
    active = null;
  }
  // The marks have to go: now, or once the user's press on the button has ended.
  function retire() { if (press) press.due = true; else clear(); }
  // Why: the Cancel leaves at pointerdown, and the worker then takes the marks away. A button that goes while it is
  //   held gives the end of the press to the page: Chrome sends the click to a parent, and a dialog that closes on a
  //   click outside it would close (#12983).
  //   The second press of a double-click would meet what the page has under the button.
  // What: a press on the button of `host` by pointer `id` is under way until a pointercancel, the window's blur, a press
  //   elsewhere, RELEASE_MS after its click or its pointerup, or PRESS_MS in all when no end arrives. Until then the
  //   marks neither move nor go, and a click of this press that misses the button is kept from the page. A press on
  //   the button takes over from the one before, and what that one had to do (`due`) with it. After the click
  //   (`clicked`) only the wait for a second press is left, which a `show` ends.
  // Test: tests/js/agent_marks.test.mjs `the marks stay until the press ends, and its click reaches no page element`,
  //   `the marks go in bounded time when the end of a press never arrives`,
  //   `the second press of a double-click stays on the button and reaches no page element`; real Chromium:
  //   tests/extension/test_cancel_dialogs_live.mjs.
  function begin(host, id) {
    const due = press?.due === true;
    if (press) press.due = false;
    end();
    const on = {
      pointerdown:event => { if (!met(host, event)) end(); },
      pointerup:event => { if (event.pointerId === id) endIn(RELEASE_MS); },
      pointercancel:event => { if (event.pointerId === id) end(); },
      blur:event => { if (event.target === window) end(); },
      click:event => {
        if (press.clicked || met(host, event) || !event.isTrusted || event.detail === 0) return;
        event.preventDefault();
        event.stopImmediatePropagation();
        end();
      }};
    press = {on, due, clicked:false, timer:null};
    for (const [type, fn] of Object.entries(on)) window.addEventListener(type, fn, true);
    endIn(PRESS_MS);
  }
  // Is `event` of the window on the button? In a shadow root of the page its target is an element around that root.
  function met(host, event) {
    if (event.target === host) return true;
    const root = host.getRootNode();
    return root !== document && root.elementFromPoint?.(event.clientX, event.clientY) === host;
  }
  function endIn(ms) {
    clearTimeout(press.timer);
    press.timer = setTimeout(end, ms);
  }
  function end() {
    if (!press) return;
    const {on, due, timer} = press;
    press = null;
    clearTimeout(timer);
    for (const [type, fn] of Object.entries(on)) window.removeEventListener(type, fn, true);
    if (due) clear();
  }
  // #12983: above the page's own top layer where Chrome allows it; a page may refuse, and the marks stay drawn.
  function raise(element) {
    try {
      element.popover = "manual";
      element.showPopover?.();
    } catch { /* Drawn in the document all the same. */ }
  }
  // Does a press at the middle of the button reach it? Chrome's hit test leaves out what a modal dialog makes inert.
  //   #14662: marks without a button only have to be in the page.
  function pressable({element, cancel}) {
    if (!element.isConnected || !cancel) return element.isConnected;
    const box = cancel.getBoundingClientRect(), root = element.getRootNode();
    return root.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2) === element;
  }
  // Why: the button takes the hit test, and a page element under it must not read as covered or refuse a click. With the
  //   marks in a shadow root of the page, a test outside that root answers with the element around it, which can cover
  //   a slotted element for real (#12983).
  // What: the element of `root` at `x`, `y` as if the marks were not there: when our host or an element around it takes
  //   the hit, asks once more with the button out of hit testing. All of it runs before Chrome draws or hears a press.
  // Test: tests/js/agent_marks.test.mjs `a hit test past the marks also sees what is slotted under the button`; real
  //   Chromium: tests/extension/test_cancel_dialogs_live.mjs.
  function past({element, cancel}, root, x, y) {
    const hit = root?.elementFromPoint?.(x, y);
    let mark = element;
    while (mark && mark !== hit) mark = mark.getRootNode().host;
    if (!mark) return hit;
    cancel.style.pointerEvents = "none";
    try { return root.elementFromPoint(x, y); } finally { cancel.style.pointerEvents = "auto"; }
  }
  // The open modal dialogs and full-screen elements under `root`, the last in the document first, each followed by its
  //   own shadow root, in which a child shows when the element has no slot; a content script sees closed roots too.
  function modals(root, found = []) {
    for (const node of root.querySelectorAll("*")) {
      let inner = null;
      try { inner = chrome.dom.openOrClosedShadowRoot(node); } catch { /* An element that cannot have one. */ }
      if (node.matches(":modal")) found.unshift(...[node, inner].filter(Boolean));
      if (inner) modals(inner, found);
    }
    return found;
  }
  // Why: Chrome makes everything outside the top modal dialog or the full-screen element inert, a popover above it too,
  //   so a press on Cancel would fall through to the page; and a page that opens a dialog or full screen, or rebuilds
  //   its document, would cover the marks or take them away (#12983).
  // What: when the button cannot be pressed, puts the marks into the open modal dialog or full-screen element in which
  //   it can, else into the document, each time as the newest of the top layer. False when no place works, as over a
  //   full-screen video or frame, which shows no child; the marks are then in the document.
  // Test: tests/js/agent_marks.test.mjs `the marks go into the open dialog where the button can be pressed and come back`,
  //   `the marks go into the full-screen element, or its shadow root, and wait while a video is full screen`,
  //   `the marks go above what the page opened later, and come back after the page removed them`; real Chromium:
  //   tests/extension/test_cancel_live.mjs.
  function place(drawn) {
    if (pressable(drawn)) return true;
    let dialogs = [];
    try { if (drawn.cancel) dialogs = modals(document); } catch { /* A Chrome without :modal. */ }
    for (const home of [...dialogs, document.documentElement]) {
      home.append(drawn.element);
      raise(drawn.element);
      if (pressable(drawn)) return true;
    }
    return false;
  }
  // #12983: looks each LOOK_MS whether the button can still be pressed. No event tells of a dialog in a shadow root or
  //   of a removed parent. A page where no place works is tried less often, down to once in LOOK_REST looks.
  function guard(drawn) {
    let rest = 0, next = 1;
    return setInterval(() => {
      if (drawn.concealed || press || document.hidden || rest-- > 0) return;
      next = place(drawn) ? 1 : Math.min(next * 2, LOOK_REST);
      rest = next - 1;
    }, LOOK_MS);
  }
  // Why: only the user may cancel. The root is closed and a script's click is not trusted, so the page cannot; the
  //   agent's own click is trusted, so `point` moves the banner away first and cancel.js drops a click there.
  //   A page can close the dialog the banner is in at pointerdown or mousedown, and then no click arrives.
  // What: the button of the banner in `host`. A press tells the worker its point, once, at pointerdown; the worker
  //   takes the tab from the sender. A click without one sends too: a keyboard's or a screen reader's (`detail` 0), or
  //   one whose pointerdown the page swallowed. The press leaves the page's focus and selection alone and does not
  //   bubble to the page. A second press while the marks only wait to go tells nothing: the Cancel is done. Its style is inline, so no page policy unstyles it.
  // Test: tests/js/agent_marks.test.mjs `only a trusted click on the button sends the cancel`,
  //   `one press sends one cancel, at its pointerdown`; real Chromium: tests/extension/test_cancel_dialogs_live.mjs.
  function button(host) {
    const cancel = document.createElement("button");
    cancel.setAttribute("type", "button");
    cancel.setAttribute("tabindex", "-1");
    cancel.setAttribute("aria-label", "Cancel the agent's work in this tab");
    cancel.textContent = "Cancel";
    cancel.style.cssText = `all: initial; pointer-events: auto; cursor: pointer; flex: none; margin-left: 10px;
      padding: 0 8px; border-radius: 8px; background: #FFFFFF; color: #B7410E; user-select: none;
      font: 600 12px/16px system-ui, sans-serif;`;
    const tell = event => {
      try {
        Promise.resolve(chrome.runtime.sendMessage({type:"trusty-cancel", x:event.clientX, y:event.clientY})).catch(() => {});
      } catch { /* The extension was reloaded, which dropped the agent's link. */ }
    };
    for (const type of ["pointerdown", "mousedown", "pointerup", "mouseup", "click", "dblclick"]) {
      cancel.addEventListener(type, event => event.stopPropagation());
    }
    let told = null; // The press that has sent; its click does not send again.
    cancel.addEventListener("pointerdown", event => {
      if (!event.isTrusted || !event.isPrimary || event.button !== 0) return;
      begin(host, event.pointerId);
      told = event.pointerId;
      if (!press.due) tell(event);
    });
    cancel.addEventListener("mousedown", event => event.preventDefault());
    cancel.addEventListener("click", event => {
      event.preventDefault();
      if (!event.isTrusted) return;
      const again = told !== null && event.detail !== 0;
      if (event.detail !== 0) told = null;
      if (!again) tell(event);
      if (again && press) {
        press.clicked = true;
        endIn(RELEASE_MS);
      }
    });
    return cancel;
  }
  // #12983: `text` cut to `width` by whole characters, with an ellipsis.
  function fit(pen, text, width) {
    if (pen.measureText(text).width <= width) return text;
    const kept = [...text];
    while (kept.length && pen.measureText(kept.join("") + "…").width > width) kept.pop();
    return kept.join("") + "…";
  }
  // Why: a page can move our host into a canvas of its own and copy it with drawElementImage (HTML in canvas, stable in
  //   Chrome 159), closed root and all. Chrome leaves a canvas that is not origin-clean out of such a copy, both when it
  //   paints the copy and when it hands it out (HTMLCanvasPainter::PaintReplaced, GetCanvasSnapshot) (#12983).
  // What: makes the canvas of `pen` not origin-clean by drawing once with a filter in `currentcolor`, which could show a
  //   visited link's colour (FilterEffectBuilder, kDropShadow), and empties it. True only when Chrome then refuses to
  //   read it back, by the same flag; false in a Chrome that does not, where no name may be drawn. A new size makes the
  //   canvas clean again, so each `write` seals it anew, and no page script runs in between.
  // Test: tests/js/agent_marks.test.mjs `a name is drawn only on a canvas Chrome refuses to read back`; real Chromium:
  //   tests/extension/test_banner_copy_live.mjs.
  function seal(pen) {
    pen.filter = "drop-shadow(0 0 0 currentcolor)";
    pen.fillRect(0, 0, 1, 1);
    pen.filter = "none";
    pen.clearRect(0, 0, LINE.width, LINE.height);
    try { pen.getImageData(0, 0, 1, 1); } catch (error) { return error?.name === "SecurityError"; }
    return false;
  }
  // Why: the names tell whose work the user has open, so the page must not learn them; but its window.find searches the
  //   text of a closed shadow root too, one guess at a time (#12983).
  // What: the banner's line is drawn as pixels, and the canvas is always LINE in size, so neither its text, its length
  //   nor whether it holds names shows outside the closed root. Each part is drawn by itself: a name in a
  //   right-to-left script does not reorder the rest. A long name is cut; the shorter one keeps its room. A missing
  //   name leaves the general words, and so do both when the canvas cannot be sealed. A screen reader gets the
  //   uncut names from the label, which no page API returns from a closed root. The font is a generic one only: the page can define any other family, and the parts of it
  //   that Chrome then loads would tell the page the letters.
  // Test: tests/js/agent_marks.test.mjs `the names are drawn, never written, and nothing outside them changes`,
  //   `long and odd names are cut and stay plain text`; real Chromium: tests/extension/test_banner_names_live.mjs.
  function write({banner, line}, workflow, client, project) {
    const scale = Math.max(2, Math.ceil(globalThis.devicePixelRatio || 1)), pen = line.getContext("2d");
    line.width = LINE.width * scale; // Also empties it.
    line.height = LINE.height * scale;
    pen?.scale(scale, scale);
    if (!pen || !seal(pen)) client = project = null;
    banner.setAttribute("aria-label", client || project
      ? `Trusty Browser is controlling this tab · ${client || "An agent"} is working in ${project || "this tab"}`
      : "Trusty Browser is controlling this tab · " + workflow);
    if (!pen) return; // The label, the button and the border are left.
    pen.font = "600 12px system-ui, sans-serif";
    pen.fillStyle = "#FFFFFF";
    pen.textBaseline = "middle";
    pen.direction = "ltr";
    const width = text => pen.measureText(text).width, lead = "trusty-browser · ", between = " is working in ";
    let who = client || "An agent", where = project || "this tab";
    const room = LINE.width - width(lead) - width(between), half = room / 2;
    if (width(who) + width(where) > room) {
      who = fit(pen, who, Math.max(half, room - width(where)));
      where = fit(pen, where, room - width(who));
    }
    let x = 0;
    for (const part of [lead, who, between, where]) {
      pen.fillText(part, x, LINE.height / 2);
      x += width(part);
    }
  }
  // #12983: the agent is about to click at `at`: a banner there goes to the other edge of the page.
  function dodge(banner, at) {
    const box = banner.getBoundingClientRect();
    if (at[0] < box.left - 2 || at[0] > box.right + 2 || at[1] < box.top - 2 || at[1] > box.bottom + 2) return;
    banner.className = banner.className === "banner" ? "banner low" : "banner";
  }
  function conceal(on) {
    active.concealed = on;
    active.element.style.setProperty("display", on ? "none" : "block", "important");
  }
  // #12983: the host keeps the 3px border and the glow inside it. The glow stands still, so it asks nothing of a user who
  //   wants less motion, costs no frames and shows a page nothing in document.getAnimations(). A fixed box above the
  //   page moves nothing in it. The banner is a small pill at the top centre, of one size whatever it says.
  //   A page narrower than the pill cuts the line, never the button.
  // #14662: `cancellable`: the running worker can cancel. An older one gets no button, and then nothing here looks
  //   after one. Test: tests/js/agent_marks.test.mjs `a worker that does not say it can cancel gets the marks
  //   without the button, and they stay at rest`.
  function draw(cancellable) {
    const element = document.createElement("div");
    element.style.cssText = `
      all: initial !important;
      position: fixed !important;
      inset: 0 !important;
      display: block !important;
      box-sizing: border-box !important;
      border: 3px solid #B7410E !important;
      box-shadow: inset 0 0 28px 6px rgba(183, 65, 14, .55) !important;
      z-index: 2147483647 !important;
      pointer-events: none !important;
    `;
    const root = element.attachShadow({mode:"closed"});
    const style = document.createElement("style");
    style.textContent = `
      div { all: initial; pointer-events: none; }
      .banner { position: fixed; top: 6px; left: 50%; transform: translateX(-50%); display: flex;
        box-sizing: border-box; max-width: calc(100vw - 12px); padding: 4px 12px; border-radius: 12px;
        background: #B7410E;
        box-shadow: 0 1px 4px rgba(0,0,0,.35); }
      canvas { all: initial; pointer-events: none; display: block; flex: 0 1 auto; min-width: 0; object-fit: cover;
        object-position: left; overflow: hidden; white-space: nowrap; color: #FFFFFF; font: 600 12px/16px system-ui, sans-serif; }
      .low { top: auto; bottom: 6px; }
      .ring { position: fixed; display: block; width: 28px; height: 28px; margin: -14px 0 0 -14px;
        box-sizing: border-box; border: 3px solid #B7410E; border-radius: 50%; background: rgba(183,65,14,.2); }
      .pointer { position: fixed; display: block; width: 14px; height: 20px; background: #B7410E;
        clip-path: polygon(0 0, 0 100%, 30% 76%, 50% 100%, 66% 94%, 46% 70%, 86% 70%); }
    `;
    const banner = document.createElement("div");
    banner.className = "banner";
    banner.setAttribute("role", "status");
    const line = document.createElement("canvas");
    line.style.cssText = `width: ${LINE.width}px; height: ${LINE.height}px;`;
    // Chrome draws no canvas in a page whose JavaScript is off, but this text in its place; elsewhere it is not shown.
    line.textContent = "trusty-browser · An agent is working in this tab";
    const cancel = cancellable ? button(element) : null, drawn = {element, root, banner, line, cancel, concealed:false};
    banner.append(line);
    root.append(style, banner);
    // The page checks of pages.js and pages_read.js look past the marks; the page's own world cannot read this. The
    //   field keeps a page element with the id `trustyOverlay` from being taken for them.
    if (cancel) {
      banner.append(cancel);
      globalThis.trustyOverlay = {host:element, at:(root, x, y) => past(drawn, root, x, y)};
    }
    document.documentElement.append(element);
    raise(element);
    if (cancel) drawn.look = guard(drawn);
    return drawn;
  }
  chrome.runtime.onMessage.addListener((message, sender, reply) => {
    if (sender.id !== chrome.runtime.id || window !== top || message.type !== "trusty-control-indicator") return;
    if (message.action === "clear") {
      if (active?.claim === message.claim) retire();
      reply({shown:false});
      return;
    }
    // #12983: a ring and a pointer whose tip is the click or type point, in viewport CSS pixels, for POINT_MS.
    if (message.action === "point") {
      const at = [message.x, message.y];
      if (!active || active.claim !== message.claim || !at.every(Number.isFinite)) return reply({shown:false});
      if (active.cancel && !press) dodge(active.banner, at);
      const marks = ["ring", "pointer"].map(name => {
        const mark = document.createElement("div");
        mark.className = name;
        mark.style.cssText = `left: ${at[0]}px; top: ${at[1]}px;`;
        return mark;
      });
      active.root.append(...marks);
      setTimeout(() => { for (const mark of marks) mark.remove(); }, POINT_MS);
      reply({shown:true});
      return;
    }
    // #12983: page_screenshot hides the marks for its capture, then shows them again. `display`, not
    //   `visibility`: the shadow stylesheet's `all: initial` would make each child visible again.
    if (message.action === "conceal") {
      if (active && !(press && message.on)) conceal(message.on === true); // Not under the user's finger.
      reply({shown:Boolean(active)});
      return;
    }
    if (message.action !== "show" || !message.claim || !message.workflow ||
        !Number.isFinite(message.ttl_ms) || message.ttl_ms <= 0) return;
    // #12983: new work in the tab, so the button is live again at once.
    if (press?.clicked) {
      press.due = false;
      end();
    }
    // #12983: each op shows again under the same claim; the drawn marks stay and only the timer restarts.
    //   So do they under the user's finger, for the new claim, and what was due before does not end it.
    if (active && (press || active.claim === message.claim)) {
      clearTimeout(active.timer);
      active.claim = message.claim;
      if (press) press.due = false;
    } else {
      clear();
      active = Object.assign(draw(message.cancel === true), {claim:message.claim}); // `guard` reads the same object.
    }
    write(active, message.workflow, message.client, message.project); // Also for the pixel ratio of now.
    active.timer = setTimeout(retire, message.ttl_ms);
    // #12983: a show that lands while page_screenshot has the tab concealed draws hidden.
    if (message.concealed === true && !press) conceal(true);
    if (!active.concealed && !press) place(active);
    reply({shown:active.element.isConnected});
  });
})();
