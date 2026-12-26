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
  let active = null;
  const BANNER = "trusty-browser · An agent is working in this tab";
  const REVIVE = 5; // #12983: how often the marks come back after the page removed them.
  const POINT_MS = 1000; // #12983: how long the pointer stays at a click or type point.
  function clear() {
    if (!active) return;
    clearTimeout(active.timer);
    active.watch?.disconnect();
    active.element.remove();
    globalThis.trustyOverlay = null;
    active = null;
  }
  // #12983: above the page's own top layer where Chrome allows it; a page may refuse, and the marks stay drawn.
  function raise(element) {
    try {
      element.popover = "manual";
      element.showPopover?.();
    } catch { /* Drawn in the document all the same. */ }
  }
  // Why: a page that rebuilds its document must not take the user's Cancel away (#12983).
  // What: puts removed marks back, REVIVE times at most, so a page that fights them gets no endless loop. A
  //   hostile page still wins; the README names the user's other ways to stop.
  // Test: tests/js/agent_marks.test.mjs `marks the page removed come back a bounded number of times`.
  function guard(element) {
    if (typeof MutationObserver !== "function") return null;
    let left = REVIVE;
    const watch = new MutationObserver(() => {
      if (element.isConnected || !document.documentElement || left-- <= 0) return;
      document.documentElement.append(element);
      raise(element);
    });
    watch.observe(document, {childList:true});
    watch.observe(document.documentElement, {childList:true});
    return watch;
  }
  // Why: only the user may cancel. The root is closed and a script's click is not trusted, so the page cannot; the
  //   agent's own click is trusted, so `point` moves the banner away first and cancel.js drops a click there.
  // What: the button of the banner. Its press leaves the page's focus and selection alone, and tells the worker the
  //   click's point; the worker takes the tab from the sender. Its style is inline, so no page policy unstyles it.
  // Test: tests/js/agent_marks.test.mjs `only a trusted click on the button sends the cancel`.
  function button() {
    const cancel = document.createElement("button");
    cancel.setAttribute("type", "button");
    cancel.setAttribute("tabindex", "-1");
    cancel.setAttribute("aria-label", "Cancel the agent's work in this tab");
    cancel.textContent = "Cancel";
    cancel.style.cssText = `all: initial; pointer-events: auto; cursor: pointer; display: inline-block; margin-left: 10px;
      padding: 0 8px; border-radius: 8px; background: #FFFFFF; color: #B7410E; user-select: none;
      font: 600 12px/16px system-ui, -apple-system, sans-serif;`;
    cancel.addEventListener("mousedown", event => event.preventDefault());
    cancel.addEventListener("click", event => {
      event.preventDefault();
      event.stopPropagation();
      if (!event.isTrusted) return;
      try {
        Promise.resolve(chrome.runtime.sendMessage({type:"trusty-cancel", x:event.clientX, y:event.clientY})).catch(() => {});
      } catch { /* The extension was reloaded, which dropped the agent's link. */ }
    });
    return cancel;
  }
  // #12983: the agent is about to click at `at`: a banner there goes to the other edge of the page.
  function dodge(banner, at) {
    const box = banner.getBoundingClientRect();
    if (at[0] < box.left - 2 || at[0] > box.right + 2 || at[1] < box.top - 2 || at[1] > box.bottom + 2) return;
    banner.className = banner.className === "banner" ? "banner low" : "banner";
  }
  // #12983: the host keeps the 3px border; the banner is a small pill at the top centre.
  function draw(workflow) {
    const element = document.createElement("div");
    element.style.cssText = `
      all: initial !important;
      position: fixed !important;
      inset: 0 !important;
      display: block !important;
      box-sizing: border-box !important;
      border: 3px solid #B7410E !important;
      z-index: 2147483647 !important;
      pointer-events: none !important;
    `;
    const root = element.attachShadow({mode:"closed"});
    const style = document.createElement("style");
    style.textContent = `
      div { all: initial; pointer-events: none; }
      .banner { position: fixed; top: 6px; left: 50%; transform: translateX(-50%); display: block;
        padding: 4px 12px; border-radius: 12px; background: #B7410E; color: #FFFFFF;
        font: 600 12px/16px system-ui, -apple-system, sans-serif; white-space: nowrap;
        box-shadow: 0 1px 4px rgba(0,0,0,.35); }
      .low { top: auto; bottom: 6px; }
      .ring { position: fixed; display: block; width: 28px; height: 28px; margin: -14px 0 0 -14px;
        box-sizing: border-box; border: 3px solid #B7410E; border-radius: 50%; background: rgba(183,65,14,.2); }
      .pointer { position: fixed; display: block; width: 14px; height: 20px; background: #B7410E;
        clip-path: polygon(0 0, 0 100%, 30% 76%, 50% 100%, 66% 94%, 46% 70%, 86% 70%); }
    `;
    const banner = document.createElement("div");
    banner.className = "banner";
    banner.setAttribute("role", "status");
    banner.setAttribute("aria-label", "Trusty Browser is controlling this tab · " + workflow);
    banner.textContent = BANNER;
    banner.append(button());
    root.append(style, banner);
    document.documentElement.append(element);
    raise(element);
    // The page checks of pages.js and pages_read.js look past the marks; the page's own world cannot read this.
    globalThis.trustyOverlay = element;
    return {element, root, banner, watch:guard(element)};
  }
  chrome.runtime.onMessage.addListener((message, sender, reply) => {
    if (sender.id !== chrome.runtime.id || window !== top || message.type !== "trusty-control-indicator") return;
    if (message.action === "clear") {
      if (active?.claim === message.claim) clear();
      reply({shown:false});
      return;
    }
    // #12983: a ring and a pointer whose tip is the click or type point, in viewport CSS pixels, for POINT_MS.
    if (message.action === "point") {
      const at = [message.x, message.y];
      if (!active || active.claim !== message.claim || !at.every(Number.isFinite)) return reply({shown:false});
      dodge(active.banner, at);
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
      active?.element.style.setProperty("display", message.on ? "none" : "block", "important");
      reply({shown:Boolean(active)});
      return;
    }
    if (message.action !== "show" || !message.claim || !message.workflow ||
        !Number.isFinite(message.ttl_ms) || message.ttl_ms <= 0) return;
    // #12983: each op shows again under the same claim; the drawn marks stay and only the timer restarts.
    if (active?.claim === message.claim && active.element.isConnected) clearTimeout(active.timer);
    else {
      clear();
      active = {claim:message.claim, ...draw(message.workflow)};
    }
    active.timer = setTimeout(clear, message.ttl_ms);
    // #12983: a show that lands while page_screenshot has the tab concealed draws hidden.
    if (message.concealed === true) active.element.style.setProperty("display", "none", "important");
    reply({shown:active.element.isConnected});
  });
})();
