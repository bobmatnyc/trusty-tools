// #14813: the attached page in the Architect side panel: what the composer shows, and what became of it.
// Why: the owner must see which page goes with a message before it goes, be able to take it off, and read why a page
//   cannot go along. What is shown is what is sent.
// What: follows the active tab of this panel's window. `attached()` is the page on screen, or null. `line(message)` is
//   what a sent message says of its page. The worker (panel_page.js) reads the tab and the broker; this page reads neither.
//   A title is page text: it goes through textContent into a line of its own, without the characters that change the
//   direction of text. The site and the panel's own words each stand in another element.
//   Loaded before architect_panel.js, whose `resized` and `renderMessages` it calls.
// Test: tests/extension/test_panel_page.mjs.
const AttachedPage = (() => {
  const el = id => document.getElementById(id);
  const RULE = "This gives the Architect, and one session it names, access to this page only, hidden content, field values such as passwords and the frames Trusty Browser can read included, for 30 minutes at most and not after it changes. Their other browser access stays as it is.";
  // `card`: why the page on screen cannot go along; `pages`: why no page can (panel_page.js).
  const BLOCKED = {
    no_tab:"This window shows no tab to attach.",
    loading:"The page is still loading.",
    restricted:"Chrome does not let extensions read this page.",
    no_access:"Trusty Browser cannot read this page. On a website, select Connect in its popup.",
    too_long:"The address of this page is too long.",
    old:"Update Trusty Browser on this machine to attach pages.",
    no_session:"No Architect session may open pages yet. Set architect_session in panel.json.",
  };
  // The frames no read may enter; a number is all that comes from the page.
  const MOST = 20; // pages.js DENIED_FRAMES
  const closed = count => count === undefined ? "" : count === null ? "Trusty Browser could not check the frames in this page."
    : "The Architect cannot read the frames of " + (count === 1 ? "1 other site" : (count < MOST ? count : MOST + " or more") + " other sites") + " in this page.";
  // Without these a title could turn round the text after it, or end the run it is isolated in.
  const TURNS = /[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g;
  const words = title => title.replace(TURNS, "").trim() || "Untitled page";
  const AGAIN = " To share it again, attach it to a new message.";
  const ENDED = {
    DocumentChanged:"The page changed, so the Architect cannot use it any more." + AGAIN,
    TabNotFound:"The tab was closed, so the Architect cannot use this page any more.",
    PageExpired:"The 30 minutes for this page are over." + AGAIN,
    PageLinkLost:"Trusty Browser restarted, so the Architect cannot open this page any more." + AGAIN,
    BrowserRestarted:"Chrome restarted, so the Architect cannot open this page any more." + AGAIN,
    UserCancelled:"You cancelled the work on this page." + AGAIN,
    HandoffReleased:"The Architect is done with this page." + AGAIN,
    HandoffIdle:"The Architect did not use this page for 5 minutes, or the clock of this Mac was changed, so it cannot use it any more." + AGAIN,
    HandoffEnded:"The Architect no longer has this page." + AGAIN,
  };
  const NOW = {
    DocumentChanged:"The tab shows another page now, so the Architect cannot use this one.",
    TabNotFound:ENDED.TabNotFound,
  };
  const WAITING = {
    TabClaimed:"Another session is working in this tab, so the Architect cannot open the page yet.",
    PermissionNeeded:"Trusty Browser has no access to this site. Select Connect in its popup.",
  };
  let card = null, pages = "unknown", removed = false, states = {}, window_ = null, asked = 0, drawn = "";
  let polls = 0, newest = 0, told = new Set(); // `told`: the rows on the messages when `states` was asked for.
  const host = origin => { try { return new URL(origin).host; } catch { return ""; } };
  const usable = () => pages === "ready" && !removed && !!card?.page;
  const attached = () => usable() ? card.page : null;

  function draw() {
    // Nothing is said before the broker told whether pages can go along, or before the tab was read.
    const known = pages !== "unknown" && (pages !== "ready" || card !== null);
    const why = pages !== "ready" ? BLOCKED[pages] : BLOCKED[card?.blocked];
    const view = !known ? {} : why ? {title:"No page attached", note:why}
      : removed ? {title:"No page attached", button:"Attach page"}
      : {title:words(card.page.title), site:host(card.page.origin), note:RULE, frames:closed(card.denied), button:"Remove page"};
    const next = JSON.stringify(view);
    if (next === drawn) return;
    drawn = next;
    resized(() => {
      el("page").hidden = !known;
      el("page").className = view.site ? "attached" : "";
      el("page-title").textContent = view.title ?? "";
      el("page-title").title = view.site ? view.title : "";
      el("page-site").textContent = view.site ?? "";
      el("page-note").textContent = view.note ?? "";
      el("page-frames").textContent = view.frames ?? "";
      const button = el("page-toggle");
      button.hidden = !view.button;
      button.ariaLabel = button.title = view.button ?? "Remove page";
      button.textContent = view.button === "Attach page" ? view.button : view.button ? "\u00d7" : "";
    });
  }
  const ask = message => chrome.runtime.sendMessage(message).catch(() => null);
  // The page of the window's active tab; the answer of the last question counts.
  async function refresh() {
    const mine = ++asked;
    window_ = (await chrome.windows.getCurrent()).id;
    const reply = await ask({type:"panel_page", window:window_});
    if (mine !== asked) return;
    card = reply?.ok === true ? reply.card : {blocked:"no_tab"};
    draw();
  }
  function show(next) {
    asked++;
    card = next;
    draw();
  }
  // Why: Chrome tells of no frame that a page adds or removes. What: a poll of the panel reads the card again too.
  // Test: `the frames line corrects itself while the owner writes, without a tab event`.
  function polled() {
    void refresh();
    return poll();
  }
  // What the broker says about pages, on every poll and after a send. A broker that does not answer changes nothing,
  //   and neither does an answer that comes after the one to a later question.
  async function poll() {
    const mine = ++polls, rows = new Set(data.threads.flatMap(t => (t.messages ?? []).map(m => m.page)));
    const reply = await ask({type:"panel_pages"});
    if (reply?.ok !== true || mine < newest) return;
    newest = mine;
    told = rows;
    if (reply.pages !== "unknown") pages = reply.pages;
    states = reply.states ?? {};
    draw();
    renderMessages(current());
  }
  // Why: a title can read like the panel's own words. What: {title, site, state}: the page's name, its site and what
  //   became of it; `state` alone is the panel's. null for a message without a page, no `title` when the page is not known.
  //   #14815: once the page was handed over, every state speaks of the session that has it, not of the Architect.
  //   A row that no answer covers yet is null too: only a question asked after the send can find that a link has ended.
  // Test: `the panel says what became of a message's page`, `a title cannot pass for the panel's own words`,
  //   `a page link is called ended only by an answer to a question asked after the send`,
  //   `the panel names the session a page was handed to`.
  function line(message) {
    if (typeof message.page !== "string") return null;
    const row = states[message.page];
    if (!row) return told.has(message.page) ? {state:"The link to the attached page has ended."} : null;
    const by = row.session ? "session " + row.session : "";
    const said = state => ({title:words(row.title ?? ""), site:host(row.origin),
      state:by ? state.replace(/\b([Tt]he) Architect\b/, (_, the) => the + " " + by) : state});
    if (row.state === "ended") return said(ENDED[row.error] ?? "Its link has ended (" + row.error + ").");
    if (row.now) return said(NOW[row.now]);
    if (row.state === "opened") return said("The Architect opened it.");
    if (row.state === "handed") return {...said(""), state:"The Architect handed it to the " + by + ", which holds it now."};
    if (row.state === "waiting") return said(WAITING[row.error] ?? "The Architect has not opened it yet.");
    return said("Its state is unknown while the browser is not connected.");
  }

  document.addEventListener("DOMContentLoaded", () => {
    el("page-toggle").addEventListener("click", () => { removed = !removed; draw(); });
    const moved = window => { if (window === window_) void refresh().then(poll); };
    // Asked again after a tab moved to another window: this panel can have moved with it.
    const rewindowed = () => { void refresh().then(poll); };
    chrome.tabs.onActivated.addListener(({windowId}) => moved(windowId));
    chrome.tabs.onUpdated.addListener((_, info, tab) => {
      if (!tab.active || tab.windowId !== window_) return;
      // A page can change its title every second; only another address or a finished load asks the broker again.
      if ("url" in info || info.status === "complete") moved(tab.windowId);
      else if ("title" in info || "status" in info) void refresh();
    });
    chrome.tabs.onRemoved.addListener(() => { void poll(); });
    chrome.tabs.onAttached.addListener(rewindowed);
    chrome.tabs.onDetached.addListener(rewindowed);
    void refresh();
  });
  // What goes to the worker beside the page: the panel's window, the number of closed frames on screen and, as `told`,
  //   the words the owner sees beside the page now. #14815: read from the screen, never from RULE: the broker lets the
  //   page go to a second session only when they are the sentence that names one.
  const beside = () => ({window:window_, denied:card?.denied, told:el("page").hidden ? "" : el("page-note").textContent});
  return {attached, beside, line, poll:polled, show};
})();
