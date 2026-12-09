// Keep the indicator in the extension's isolated world and outside the site's stylesheet.
// #12983: the border carries a banner saying an agent is working here, inside a closed shadow root, so page CSS
//   and page script reach neither, and draws the agent's pointer at each click or type point. Nothing in it takes
//   pointer events, so every click reaches the page.
// Test: tests/js/agent_marks.test.mjs `the content banner sits in a closed shadow root and takes no pointer events`,
//   `the content pointer marks the point for a second and only under the shown claim`.
(() => {
  if (globalThis.trustyIndicatorInstalled) return;
  globalThis.trustyIndicatorInstalled = true;
  let active = null;
  const BANNER = "trusty-browser · An agent is working in this tab";
  const POINT_MS = 1000; // #12983: how long the pointer stays at a click or type point.
  function clear() {
    if (!active) return;
    clearTimeout(active.timer);
    active.element.remove();
    active = null;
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
    root.append(style, banner);
    document.documentElement.append(element);
    return {element, root};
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
