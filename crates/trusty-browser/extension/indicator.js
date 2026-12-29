// The global badge is private to this Chrome profile. Each border is pinned to one document.
globalThis.TrustyControlIndicator = (() => {
  const claims = new Map();
  // #12983: tab -> {client, project}, whose work its banner names; see `named`.
  const names = new Map();
  let pending = Promise.resolve();
  let codeGrants = 0;
  function serialized(task) {
    const result = pending.then(task);
    pending = result.catch(() => {});
    return result;
  }
  async function badge() {
    const names = [...new Set([...claims.values()].map(item => item.workflow))];
    const on = names.length > 0 || codeGrants > 0;
    if (on) {
      await chrome.action.setBadgeBackgroundColor({color:"#963800"});
      await chrome.action.setBadgeTextColor({color:"#FFFFFF"});
    }
    await chrome.action.setBadgeText({text:on ? "ON" : ""});
    const granted = codeGrants ? "agent access granted" : "";
    await chrome.action.setTitle({title:names.length
      ? "Trusty Browser controls " + names.join(", ") + (granted && "; " + granted)
      : granted ? "Trusty Browser: " + granted : "Trusty Browser"});
  }
  // #11239: activation-code grants show the badge while the worker's grant table is not empty.
  function grants(count) { return serialized(async () => { codeGrants = count; await badge(); }); }
  async function remove(tabId, claim) {
    const item = claims.get(tabId);
    if (!item || (claim && item.claim !== claim)) return;
    claims.delete(tabId);
    clearTimeout(item.timer);
    try {
      // #12983: bounded, so a page that never answers keeps no other tab's marks waiting.
      await bounded(chrome.tabs.sendMessage(tabId, {type:"trusty-control-indicator",action:"clear",claim:item.claim},
        {documentId:item.documentId}));
    } catch { /* A closed tab or navigated document already removed its border. */ }
    await badge();
  }
  function update(tabId, documentId, state) {
    return serialized(async () => {
      if (!Number.isFinite(state.ttl_ms) || state.ttl_ms <= 0 || !state.workflow || !state.claim || !documentId)
        throw new Error("InvalidIndicator");
      // #12983: a banner still on its way when the user pressed Cancel is not drawn.
      if (globalThis.TrustyCancel?.blocked(tabId)) throw new Error("UserCancelled");
      const previous = claims.get(tabId);
      // #12983: a banner that only comes back does not when its work ended meanwhile.
      if (state.again && previous?.claim !== state.claim) return;
      if (previous && (previous.documentId !== documentId || previous.claim !== state.claim))
        await remove(tabId, previous.claim);
      // #14662: `cancel` says that this worker takes the banner's "trusty-cancel".
      const ack = await bounded(chrome.tabs.sendMessage(tabId, {type:"trusty-control-indicator", action:"show",
        claim:state.claim,workflow:state.workflow,ttl_ms:state.ttl_ms,concealed:concealing.has(tabId),cancel:true,...names.get(tabId)}, {documentId}));
      if (!ack?.shown) throw new Error("IndicatorUnavailable");
      clearTimeout(previous?.timer);
      const timer = setTimeout(() => clear(tabId, state.claim).catch(() => {}), state.ttl_ms);
      // #12983: `until` lets the banner come back on the tab's next document for the time left.
      claims.set(tabId, {documentId, claim:state.claim, workflow:state.workflow, timer, until:Date.now() + state.ttl_ms});
      try { await badge(); } catch (error) { await remove(tabId,state.claim); throw error; }
    });
  }
  function clear(tabId, claim) { return serialized(() => remove(tabId,claim)); }
  function clearAll() {
    names.clear();
    return serialized(async () => {
      for (const tabId of [...claims.keys()]) await remove(tabId);
      await badge();
    });
  }
  // Why: the user must see which tabs the agent opened (#12983); a tab the user already had open is never moved.
  // What: puts a tab the agent opened in this window's one group titled GROUP.title, found by title on every
  //   call, so a group the user ungrouped or closed is made again and a restarted worker reuses its group. A
  //   pinned tab stays pinned and ungrouped. Calls run one at a time, so two tabs never make two groups. A
  //   rejection (Chrome refuses while the user drags a tab) is tried once more after GROUP_RETRY_MS; a second
  //   refusal (a popup or app window, no tabGroups permission) is swallowed. Each call is bounded at
  //   MARK_WAIT, so a hung call never holds a later page_open_tab.
  // Test: tests/js/agent_marks.test.mjs `the agent's tabs share one titled group per window`,
  //   `a tab the user had open keeps its own group while the agent acts on it`,
  //   `a group the user removed is made again and a refused grouping never fails the op`,
  //   `a grouping Chrome refuses once is tried again and the tab ends grouped`,
  //   `a grouping that never answers does not hold the next page_open_tab`.
  const GROUP = {title:"trusty-browser", color:"orange"}, GROUP_RETRY_MS = 300;
  let grouping = Promise.resolve();
  async function place(tabId, spec = GROUP) {
    if (typeof chrome.tabs.group !== "function" || typeof chrome.tabGroups?.query !== "function") return;
    const tab = await chrome.tabs.get(tabId);
    if (tab.pinned) return;
    const [mine] = await chrome.tabGroups.query({windowId:tab.windowId, title:spec.title});
    if (mine && tab.groupId === mine.id) return;
    const groupId = await chrome.tabs.group(mine ? {tabIds:[tabId], groupId:mine.id}
      : {tabIds:[tabId], createProperties:{windowId:tab.windowId}});
    if (!mine) await chrome.tabGroups.update(groupId, spec);
  }
  function group(tabId, spec = GROUP) {
    // `bounded` never rejects, so the chain never breaks.
    grouping = grouping.then(() => bounded(place(tabId, spec).catch(async () => {
      await new Promise(done => setTimeout(done, GROUP_RETRY_MS));
      await place(tabId, spec);
    })));
    return grouping;
  }
  // #13300: the tab the owner opened the Architect side panel in joins this window's "Architect" group, the
  //   same find-or-create as the agent's group. Test: tests/js/architect_panel.test.mjs
  //   `Open Architect groups the panel's tab under Architect and reuses the group`.
  const ARCHITECT = {title:"Architect", color:"blue"};
  const architect = tabId => group(tabId, ARCHITECT);
  // Why: the page itself must say an agent is working in it, not only the toolbar badge (#12983).
  // What: injects indicator_content.js into the tab's top document and shows its border and banner under
  //   `claim` for `ttl` ms (WORK_MS, the broker's lease TTL, refreshed by each op). A page the extension cannot
  //   draw on (chrome://, the Web Store, an origin without host access) is skipped. Bounded at MARK_WAIT; never
  //   rejects. The claim ends at grant_end (`ended`), at the TTL, and with the native link (clearAll).
  // Test: tests/js/agent_marks.test.mjs `the banner shows while the agent works and leaves when its grant ends`,
  //   `the banner comes back after the tab navigates and leaves with the native link`,
  //   `a page the extension cannot draw on is skipped and the op succeeds`.
  const WORK_MS = 60000, MARK_WAIT = 1500;
  const bounded = work => {
    let timer;
    const bound = new Promise(done => { timer = setTimeout(done, MARK_WAIT); });
    return Promise.race([work.catch(() => {}), bound]).finally(() => clearTimeout(timer));
  };
  function banner(tabId, claim, ttl, again = false) {
    if (!(ttl > 0)) return Promise.resolve();
    return bounded((async () => {
      const [hit] = await chrome.scripting.executeScript({target:{tabId, frameIds:[0]}, files:["indicator_content.js"]});
      await update(tabId, hit?.documentId, {claim, workflow:"agent", ttl_ms:ttl, again});
    })());
  }
  // Why: the banner says whose work it is, and leaves with the lease, not a minute later (#12983).
  // What: the broker's tab_mark. `who` names the holder of the tab: a banner that shows is drawn again with the names,
  //   any later one carries them. null: the lease ended, so names and marks go. Kept per tab, since two agents can share
  //   one grant. Does not wait, so the broker's reply never does. `forget` drops the names of the last holder: the tab
  //   is selected anew, or gone.
  // Test: tests/js/agent_marks.test.mjs `the banner names the holder of its tab only, and leaves when the tab is released`,
  //   `the names of the last holder end at the next select, when the tab closes and with the native link`.
  function named(tabId, who) {
    if (!who) {
      names.delete(tabId);
      void clear(tabId).catch(() => {});
      return;
    }
    names.set(tabId, {client:who.client, project:who.project});
    const item = claims.get(tabId);
    if (item) void banner(tabId, item.claim, item.until - Date.now(), true);
  }
  const forget = tabId => { names.delete(tabId); };
  // #12983: the agent starts or goes on working in `tabId` under `claim` (its grant); never rejects. Only a tab
  //   the agent `opened` joins the group (AC3); every tab it acts on shows the banner. `extra`: how many ms a long
  //   command adds, so Cancel stays on the page until it ends.
  async function working(tabId, claim, {opened = false, extra = 0} = {}) {
    if (opened) await group(tabId);
    await banner(tabId, claim, WORK_MS + extra);
  }
  // #12983: a new document in a worked tab gets the banner again, for the time the work has left.
  chrome.tabs.onUpdated.addListener((tabId, change) => {
    const item = claims.get(tabId);
    if (change.status === "complete" && item) void banner(tabId, item.claim, item.until - Date.now(), true);
  });
  // #12983: grant_end ends the work in every tab the grant marked.
  function ended(claim) {
    return serialized(async () => {
      for (const [tabId, item] of [...claims]) if (item.claim === claim) await remove(tabId, claim);
    }).catch(() => {});
  }
  // #12983: the user cancelled the tab, so its marks go, and a capture that was hiding them no longer does.
  function cancelled(tabId) {
    concealing.delete(tabId);
    return clear(tabId);
  }
  // Why: page_screenshot should not show the agent's marks (#12983), but never fails because of them.
  // What: hides (`on`) or shows again the marks in `documentId`, whatever document the claim names, since a tab
  //   that navigated may hold marks the claim no longer points at. A show sent while the tab is concealed draws
  //   its marks hidden. Best effort: bounded at MARK_WAIT, and a refused or unanswered message is ignored.
  // Test: tests/js/agent_marks.test.mjs `a refused or unanswered conceal still returns the capture`.
  const concealing = new Set();
  async function conceal(tabId, documentId, on) {
    if (on) concealing.add(tabId); else concealing.delete(tabId);
    await bounded(chrome.tabs.sendMessage(tabId, {type:"trusty-control-indicator", action:"conceal", on}, {documentId}));
  }
  // #12983: the pointer and ring at `at` (viewport CSS pixels) in the claimed document; never rejects.
  async function point(tabId, documentId, at) {
    const item = claims.get(tabId);
    if (item?.documentId !== documentId) return;
    await bounded(chrome.tabs.sendMessage(tabId, {type:"trusty-control-indicator", action:"point", claim:item.claim,
      x:at.x, y:at.y}, {documentId}));
  }
  return {update, clear, clearAll, grants, working, ended, cancelled, conceal, point, architect, named, forget};
})();
