// #14813: the page the owner attaches to an Architect panel message, worker side.
// Why: the panel shows a page, and exactly that page must go with the message; the owner must also hear what became of
//   it. The broker keeps the page in its memory only, so nothing here writes it to disk.
// What: `card(window)` reads the active tab of the panel's window into a page or the reason it cannot be attached.
//   `check` reads it again at the send and refuses PageChanged, with the new card, when tab, document, address or the
//   number of closed frames is not the one shown. `sent` keeps the page of a sent message in the browser's session
//   storage, and `states` joins it with the broker's `panel_pages` answer and with what the tab shows now. No new
//   permission: it reads only tabs the owner's Connect already opened to the extension. `shown` adds to a page how many other sites have a frame in it that no
//   read may enter: a number, so no word of the page reaches the panel with it.
// Test: tests/js/panel_page.test.mjs; the panel in tests/extension/test_panel_page.mjs.
globalThis.TrustyPanelPage = ({request, deniedFrames}) => {
  const KEY = "architect_pages", KEEP = 50, MAX_URL = 8192, MAX_TITLE = 200;
  const FRAMES_MS = 1500; // A frame that never loads would hold the answer.
  const LIFE_MS = 30 * 60000; // panel_pages.rs LIFE_SECS
  // Injected; a page that cannot run it cannot be read by the page tools either.
  function pageCard() { return [location.href, location.origin, document.title, document.readyState]; }

  async function look(tab) {
    try {
      const [hit] = await chrome.scripting.executeScript({target:{tabId:tab, frameIds:[0]}, func:pageCard});
      const [url, origin, title, state] = Array.isArray(hit?.result) ? hit.result : [];
      if ([url, origin, title, hit?.documentId].some(v => typeof v !== "string")) return null;
      // A cut can leave half a character, which the native port cannot carry.
      const cut = [...title].slice(0, MAX_TITLE).join("");
      return {tab, document:hit.documentId, url, origin, title:cut.toWellFormed?.() ?? cut, done:state === "complete"};
    } catch { return null; }
  }
  // Why: Chrome names no reason for a page it keeps closed. What: with every https site granted it is a page of Chrome
  //   itself or its store; without, the owner has not clicked Connect.
  async function closed() {
    let all = false;
    try { all = await chrome.permissions.contains({origins:["https://*/*"]}) === true; } catch { /* Taken as not granted. */ }
    return all ? "restricted" : "no_access";
  }
  // The active tab of `window`: {page} or {blocked}, one of no_tab, loading, restricted, no_access and too_long.
  async function card(window) {
    let tab;
    try { [tab] = await chrome.tabs.query({active:true, windowId:window}); } catch { /* The window is gone. */ }
    if (!Number.isInteger(tab?.id)) return {blocked:"no_tab"};
    const {done, ...page} = await look(tab.id) ?? {};
    if (!page.document) return {blocked:tab.status === "loading" ? "loading" : await closed()};
    // A page that is still arriving can be the one before it.
    // #14960: a tab also loads while only a frame does, and no event tells when that ends: then the page stays.
    // Test: `a loading frame keeps the page, and a loading page does not`.
    if (tab.status === "loading" && !done) return {blocked:"loading"};
    const {origin, url} = page;
    if (!/^https?:\/\//.test(origin) || !url.startsWith(origin) || !["", "/", "?", "#"].includes(url.charAt(origin.length))) {
      return {blocked:"restricted"};
    }
    return url.length > MAX_URL ? {blocked:"too_long"} : {page};
  }
  // Why: a page can hold frames the Architect gets nothing of, and the owner sees them as part of the page.
  // What: `card`, and beside a page `denied`: the number of sites whose frames stay closed, null when that is not known.
  //   A page without such a frame has no `denied`.
  // Test: `the card counts the sites whose frames stay closed`.
  async function shown(window) {
    const now = await card(window);
    if (!now.page) return now;
    let timer;
    const late = new Promise(done => { timer = setTimeout(done, FRAMES_MS, null); });
    const denied = await Promise.race([deniedFrames(now.page.tab).catch(() => null), late]);
    clearTimeout(timer);
    return denied === 0 ? now : {...now, denied};
  }
  const same = (a, b) => ["tab", "document", "url", "origin"].every(key => a?.[key] === b?.[key]);
  const shaped = p => !!p && typeof p === "object" && Object.keys(p).length === 5 && Number.isInteger(p.tab)
    && ["document", "url", "origin", "title"].every(key => typeof p[key] === "string");

  let unsure = null; // The last document whose send was refused because its frames did not answer.
  // Throws unless `page`, with `denied` as `shown` has it, is what the window's active tab shows now; answers it as the
  //   frame's `page`, without the count. A page whose frames answer now and then cannot refuse for ever: after one refusal
  //   for want of an answer, an unknown count on either side refuses this document no more.
  // Test: `a send goes only with the number of closed frames that is true at the send`,
  //   `an unknown number of closed frames never blocks a message for ever`.
  async function check(window, page, denied = 0) {
    const counted = denied === null || (Number.isInteger(denied) && denied >= 0);
    if (!shaped(page) || !Number.isInteger(window) || !counted) throw new Error("InvalidRequest");
    const now = await shown(window), {denied:count = 0} = now;
    const refuse = card => { throw Object.assign(new Error("PageChanged"), {card}); };
    if (!same(now.page, page)) refuse(now);
    const unknown = count === null || denied === null;
    if (count !== denied && !(unknown && unsure === page.document)) {
      if (count === null) unsure = page.document;
      refuse(now);
    }
    // The frames can take a while to answer, and the page can go meanwhile.
    if (!same((await card(window)).page, page)) refuse(await shown(window));
    const {tab, document, url, origin, title} = page;
    return {tab, document, url, origin, title};
  }

  let chain = Promise.resolve();
  // One read or write of the sent pages at a time.
  function kept(edit) {
    const step = chain.then(async () => {
      const {[KEY]:stored} = await chrome.storage.session.get(KEY);
      const rows = stored && typeof stored === "object" ? stored : {}, out = edit(rows);
      if (out !== undefined) await chrome.storage.session.set({[KEY]:out});
      return out ?? rows;
    });
    chain = step.catch(() => {});
    return step;
  }
  // A lost note leaves the message without its page's title; the send stands.
  const sent = (row, page) => kept(rows =>
    Object.fromEntries([...Object.entries(rows), [row, {...page, at:Date.now()}]].slice(-KEEP))).catch(() => {});

  // What the tab of a page sent earlier shows now: null while it is that page, else the name of what changed.
  async function drift(page) {
    try { await chrome.tabs.get(page.tab); } catch { return "TabNotFound"; }
    const now = await look(page.tab);
    return same(now, page) ? null : "DocumentChanged";
  }
  // Why: the owner must see what happened to a message's page, also when the Architect never opened it.
  // What: {pages: whether a page can go with a message ("ready", "no_session", "old", "unknown"), states: row id ->
  //   {state, error, now, title, origin}}. `state` and `error` are the broker's, and so is `session`, the one the page was
  //   handed to (#14815), which a page keeps once its link has ended. A row the broker does not know has lost its link. `now` says how the tab differs at this moment, for a link that still stands. The address goes once a link
  //   has ended.
  // Test: `the panel hears what became of each page`, `the panel hears which session a page was handed to`.
  async function states() {
    // Read before the broker is asked: a page sent meanwhile is not in its answer and has not lost its link.
    const rows = await kept(() => undefined), out = {}, over = [];
    const reply = await request({op:"panel_pages"});
    const listed = reply?.ok === true && Array.isArray(reply.pages) ? reply.pages : null;
    const pages = listed ? reply.ready === true ? "ready" : "no_session"
      : reply?.error === "InvalidOperation" ? "old" : "unknown";
    for (const [row, page] of Object.entries(rows)) {
      const known = listed?.find(p => p?.row_id === row);
      let {state = null, error = null} = known ?? {};
      if (page.ended) [state, error] = ["ended", page.ended];
      else if (listed && !known) [state, error] = ["ended", Date.now() - page.at >= LIFE_MS ? "PageExpired" : "PageLinkLost"];
      const to = known?.session ?? page.session, handed = typeof to === "string" ? {session:to} : {};
      if (state === "ended" && !page.ended) over.push([row, {ended:error, ...handed}]);
      out[row] = {state, error, now:state === "ended" ? null : await drift(page), title:page.title, origin:page.origin, ...handed};
    }
    if (over.length) {
      await kept(now => {
        for (const [row, how] of over) if (now[row]) now[row] = {title:now[row].title, origin:now[row].origin, ...how};
        return now;
      });
    }
    return {pages, states:out};
  }
  return {shown, check, sent, states};
};
