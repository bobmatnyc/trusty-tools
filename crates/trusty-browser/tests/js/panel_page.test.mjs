// #14813: the page attached to an Architect panel message, worker side (extension/panel_page.js, panel_link.js).
// Run: node --test crates/trusty-browser/tests/js/*.test.mjs
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import {codeFixture, plain, settle} from "./fixture.mjs";

const ID = "jabfhcolknbbdajilgpficniedhcfahc";
const PANEL = {id:ID, url:"chrome-extension://" + ID + "/architect_panel.html"};
const ask = (f, msg, sender = PANEL) => new Promise((resolve, reject) => {
  if (f.chrome.runtime.onMessage.fire(msg, sender, resolve) !== true) reject(new Error("not claimed"));
}).then(plain);
const ALPHA = {tab:7, document:"doc-7", url:"https://a.test/", origin:"https://a.test", title:"Alpha"};
const sends = f => f.sent.filter(m => m.op === "owner_panel_send");
// Two windows with two tabs each; 7 and 21 are the active ones.
const WINDOWS = () => ({
  7:{origin:"https://a.test", title:"Alpha", active:true}, 8:{origin:"https://b.test", title:"Beta", active:false},
  21:{origin:"https://c.test", title:"Gamma", active:true, window:2}, 22:{origin:"https://d.test", title:"Delta", active:false, window:2},
});
const panel = async ({held = true, tabs = WINDOWS()} = {}) => {
  const f = await codeFixture({tabs});
  f.perms.held = held; // Set after the start, which drops a reach without a grant.
  const {thread} = await ask(f, {type:"panel_thread"});
  return {f, thread, messages:() => f.localStore.architect_panel.threads[0].messages};
};
async function answer(f, op, fields) {
  await settle();
  const frame = f.sent.findLast(m => m.op === op);
  assert.ok(frame, op + " was sent");
  await f.native.onMessage.fire({id:frame.id, ...fields});
  await settle();
  return plain(frame);
}
async function send(f, thread, page, window = 1, row = "row-1") {
  const reply = ask(f, {type:"panel_send", thread, text:"look at this", page, window});
  const frame = await answer(f, "owner_panel_send", {ok:true, task_id:"pn-T01@1", row_id:row});
  return {frame, reply:await reply};
}
async function states(f, fields) {
  const reply = ask(f, {type:"panel_pages"});
  await answer(f, "panel_pages", fields);
  return reply;
}
const listed = (...pages) => ({ok:true, ready:true, pages});

test("the card is the active tab of the panel's own window", async () => {
  const {f} = await panel();
  assert.deepEqual(await ask(f, {type:"panel_page", window:1}), {ok:true, card:{page:ALPHA}});
  assert.equal((await ask(f, {type:"panel_page", window:2})).card.page.tab, 21);
  f.tabs.get(7).active = false;
  f.tabs.get(8).active = true;
  assert.equal((await ask(f, {type:"panel_page", window:1})).card.page.tab, 8);
  assert.deepEqual((await ask(f, {type:"panel_page", window:3})).card, {blocked:"no_tab"});
});

test("the card counts the sites whose frames stay closed", async () => {
  const {f} = await panel();
  const card = async () => (await ask(f, {type:"panel_page", window:1})).card;
  Object.assign(f.tabs.get(7), {children:["https://open.test", "https://one.test", "https://two.test"]});
  assert.deepEqual(await card(), {page:ALPHA}, "every frame may be read");
  f.perms.closed = ["https://one.test", "https://two.test"];
  const seen = await card();
  assert.deepEqual(seen, {page:ALPHA, denied:2});
  assert.doesNotMatch(JSON.stringify(seen), /one\.test|two\.test/, "a number, no text of the page's choice");
  // The page did not answer about its frames: the panel must not say there are none.
  const inject = f.chrome.scripting.executeScript;
  f.chrome.scripting.executeScript = async call => {
    if (call.func?.name === "pageFrames") throw new Error("gone");
    return inject(call);
  };
  assert.deepEqual(await card(), {page:ALPHA, denied:null});
});

test("a page that cannot be attached gives its reason and no address", async () => {
  const cases = [
    [{status:"loading"}, true, "loading"], [{origin:"chrome://settings"}, true, "restricted"], [{}, false, "no_access"],
    [{url:"https://a.test/" + "x".repeat(8192)}, true, "too_long"], [{url:"https://a.test.evil/x"}, true, "restricted"],
  ];
  for (const [over, held, blocked] of cases) {
    const tabs = WINDOWS();
    Object.assign(tabs[7], over);
    const {f} = await panel({held, tabs});
    assert.deepEqual((await ask(f, {type:"panel_page", window:1})).card, {blocked}, blocked);
  }
});

// #14960
test("a loading frame keeps the page, and a loading page does not", async () => {
  const {f, thread} = await panel();
  const card = async () => (await ask(f, {type:"panel_page", window:1})).card;
  // Chrome gives the tab as loading in both cases; `ready` is the document's own readyState.
  Object.assign(f.tabs.get(7), {status:"loading", ready:"complete"});
  assert.deepEqual(await card(), {page:ALPHA});
  assert.deepEqual((await send(f, thread, ALPHA)).frame.page, ALPHA);
  for (const ready of ["loading", "interactive"]) {
    f.tabs.get(7).ready = ready;
    assert.deepEqual(await card(), {blocked:"loading"}, ready);
  }
  const refused = await ask(f, {type:"panel_send", thread, text:"look", page:ALPHA, window:1});
  assert.deepEqual([refused.error, refused.card, sends(f).length], ["PageChanged", {blocked:"loading"}, 1]);
});

test("a send carries exactly the page shown, and only its row id is stored on disk", async () => {
  const {f, thread, messages} = await panel();
  f.tabs.get(7).title = "SYNTHETIC-TITLE " + "x".repeat(300);
  f.tabs.get(7).url = "https://a.test/SYNTHETIC-PATH#part";
  const {card} = await ask(f, {type:"panel_page", window:1});
  assert.equal([...card.page.title].length, 200);
  const {frame, reply} = await send(f, thread, card.page);
  assert.deepEqual(frame, {id:frame.id, op:"owner_panel_send", thread, text:"look at this", page:card.page});
  assert.equal(reply.ok, true);
  assert.deepEqual([messages()[0].state, messages()[0].page], ["sent", "row-1"]);
  assert.doesNotMatch(JSON.stringify([f.localStore, f.logs]), /SYNTHETIC/);
});

test("the words shown beside the page go with it, and an older broker still gets the message", async () => {
  const told = "The words on the screen.", base = thread => ({op:"owner_panel_send", thread, text:"look", page:ALPHA});
  const go = (f, thread, more = {}) => ask(f, {type:"panel_send", thread, text:"look", page:ALPHA, window:1, told, ...more});
  {
    const {f, thread, messages} = await panel(), reply = go(f, thread);
    const first = await answer(f, "owner_panel_send", {ok:false, error:"InvalidRequest"});
    assert.deepEqual(first, {id:first.id, ...base(thread), told});
    const second = await answer(f, "owner_panel_send", {ok:true, task_id:"pn-T01@1", row_id:"row-1"});
    assert.deepEqual(second, {id:second.id, ...base(thread)}, "the frame an older broker knows");
    assert.equal((await reply).ok, true);
    assert.deepEqual([sends(f).length, messages().length, messages()[0].state, messages()[0].page], [2, 1, "sent", "row-1"]);
  }
  // Any other failure can come after the message was written, so it is not sent again.
  for (const error of ["PanelInboxUnavailable", "Timeout"]) {
    const {f, thread} = await panel(), reply = go(f, thread);
    await answer(f, "owner_panel_send", {ok:false, error});
    assert.equal((await reply).error, error);
    assert.equal(sends(f).length, 1, error);
  }
  // Without a page, or from a panel that gives no words, the frame has no such field.
  for (const more of [{page:undefined}, {told:undefined}, {told:""}, {told:7}]) {
    const {f, thread} = await panel(), reply = go(f, thread, more);
    const frame = await answer(f, "owner_panel_send", {ok:true, task_id:"pn-T01@1", row_id:"row-1"});
    assert.equal("told" in frame, false, JSON.stringify(more));
    await reply;
  }
});

test("a message without a page has the frame of an older extension", async () => {
  const {f, thread, messages} = await panel();
  const reply = ask(f, {type:"panel_send", thread, text:"plain"});
  const frame = await answer(f, "owner_panel_send", {ok:true, task_id:"pn-T01@1", row_id:"row-1"});
  assert.deepEqual(Object.keys(frame).sort(), ["id", "op", "text", "thread"]);
  assert.equal((await reply).ok, true);
  assert.equal("page" in messages()[0], false);
});

test("a tab, document or address that is not the one shown sends and stores nothing", async () => {
  const changes = {
    "another tab":f => { f.tabs.get(7).active = false; f.tabs.get(8).active = true; },
    "another document":f => { f.tabs.get(7).doc = "doc-7-b"; },
    "a route of the same document":f => { f.tabs.get(7).url = "https://a.test/two"; },
    "a fragment":f => { f.tabs.get(7).url = "https://a.test/#two"; },
    "a page still loading":f => { f.tabs.get(7).status = "loading"; },
    "a lost permission":f => { f.perms.held = false; },
    "a closed window":f => { f.tabs.delete(7); f.tabs.delete(8); },
  };
  for (const [what, change] of Object.entries(changes)) {
    const {f, thread, messages} = await panel();
    change(f);
    const reply = await ask(f, {type:"panel_send", thread, text:"look", page:ALPHA, window:1});
    assert.deepEqual([reply.ok, reply.error], [false, "PageChanged"], what);
    assert.deepEqual(reply.card, (await ask(f, {type:"panel_page", window:1})).card, what);
    assert.deepEqual([sends(f).length, messages().length], [0, 0], what);
  }
  // The same page in the other window is not this window's.
  const {f, thread} = await panel();
  assert.equal((await ask(f, {type:"panel_send", thread, text:"look", page:ALPHA, window:2})).error, "PageChanged");
  // A title alone may change: it names nothing.
  f.tabs.get(7).title = "Alpha (1)";
  assert.equal((await send(f, thread, ALPHA)).reply.ok, true);
});

// Sends with `denied` as the count on screen; the broker takes what goes out.
async function sendWith(f, thread, denied) {
  const count = sends(f).length;
  const reply = ask(f, {type:"panel_send", thread, text:"look", page:ALPHA, window:1, ...(denied === undefined ? {} : {denied})});
  await settle();
  if (sends(f).length > count) await answer(f, "owner_panel_send", {ok:true, task_id:"pn-T01@1", row_id:"row-" + count});
  return reply;
}

test("a send goes only with the number of closed frames that is true at the send", async () => {
  const {f, thread, messages} = await panel();
  f.perms.closed = ["https://one.test", "https://two.test"];
  const refused = async (denied, card, what) => {
    const reply = await sendWith(f, thread, denied);
    assert.deepEqual([reply.ok, reply.error, reply.card], [false, "PageChanged", card], what);
    assert.deepEqual([sends(f).length, messages().length], [0, 0], what);
  };
  const holds = (...children) => { f.tabs.get(7).children = children; };
  holds("https://one.test");
  await refused(undefined, {page:ALPHA, denied:1}, "one was added");
  holds("https://one.test", "https://two.test");
  await refused(1, {page:ALPHA, denied:2}, "another was added");
  holds();
  await refused(2, {page:ALPHA}, "all were removed");
  for (const denied of ["1", -1, 1.5, {}]) assert.equal((await sendWith(f, thread, denied)).error, "InvalidRequest");
  holds("https://one.test");
  assert.equal((await sendWith(f, thread, 1)).ok, true);
  const [frame] = sends(f).map(plain);
  assert.deepEqual(frame, {id:frame.id, op:"owner_panel_send", thread, text:"look", page:ALPHA});
});

test("an unknown number of closed frames never blocks a message for ever", async () => {
  const {f, thread} = await panel();
  f.perms.closed = ["https://one.test"];
  f.tabs.get(7).children = ["https://one.test"];
  let deaf = true;
  const inject = f.chrome.scripting.executeScript;
  f.chrome.scripting.executeScript = async call => {
    if (deaf && call.func?.name === "pageFrames") throw new Error("gone");
    return inject(call);
  };
  // Shown as unknown and still unknown: it goes.
  assert.equal((await sendWith(f, thread, null)).ok, true);
  // A page whose frames answer now and then: the owner sends what the last refusal showed, and that ends.
  deaf = false;
  let shown = null, tries = 0;
  for (;;) {
    const reply = await sendWith(f, thread, shown);
    if (reply.ok) break;
    assert.equal(reply.error, "PageChanged");
    shown = reply.card.denied;
    deaf = !deaf;
    assert.ok(++tries < 5, "refused again and again");
  }
  assert.ok(tries > 0, "an unknown number that became known is shown first");
  // The panel's own poll can show the number again before each send that then gets no answer: one refusal, no more.
  const again = await panel();
  again.f.perms.closed = ["https://one.test"];
  again.f.chrome.scripting.executeScript = (real => async call => {
    if (call.func?.name === "pageFrames") throw new Error("gone");
    return real(call);
  })(again.f.chrome.scripting.executeScript);
  const first = await sendWith(again.f, again.thread, 1);
  assert.deepEqual([first.error, first.card], ["PageChanged", {page:ALPHA, denied:null}]);
  assert.equal((await sendWith(again.f, again.thread, 1)).ok, true);
});

test("a page of another shape is refused", async () => {
  const {f, thread} = await panel();
  for (const page of [{}, "x", {...ALPHA, html:"<p>"}, {...ALPHA, tab:"7"}, {...ALPHA, url:null}]) {
    assert.equal((await ask(f, {type:"panel_send", thread, text:"look", page, window:1})).error, "InvalidRequest");
  }
  assert.equal((await ask(f, {type:"panel_send", thread, text:"look", page:ALPHA})).error, "InvalidRequest");
  assert.equal(sends(f).length, 0);
});

test("the panel hears what became of each page", async () => {
  const {f, thread} = await panel();
  await send(f, thread, ALPHA);
  const row = async fields => (await states(f, fields)).states["row-1"];
  const waiting = listed({row_id:"row-1", state:"waiting", error:null});
  assert.deepEqual(await row(waiting), {state:"waiting", error:null, now:null, title:"Alpha", origin:"https://a.test"});
  // The tab moved on, came back, and is no longer in front: only the page counts.
  f.tabs.get(7).url = "https://a.test/two";
  assert.equal((await row(waiting)).now, "DocumentChanged");
  delete f.tabs.get(7).url;
  f.tabs.get(7).active = false;
  assert.equal((await row(listed({row_id:"row-1", state:"opened", error:null}))).now, null);
  // Not connected: what the broker said is unknown, and the link has not ended.
  assert.equal((await row({ok:false, error:"NotConnected"})).state, null);
  const tab = f.tabs.get(7);
  f.tabs.delete(7);
  assert.equal((await row(waiting)).now, "TabNotFound");
  f.tabs.set(7, tab);
  // The broker's own reason stands, and stays when the broker forgets the row.
  assert.equal((await row(listed({row_id:"row-1", state:"ended", error:"UserCancelled"}))).error, "UserCancelled");
  assert.deepEqual(await row(listed()), {state:"ended", error:"UserCancelled", now:null, title:"Alpha", origin:"https://a.test"});
  assert.equal("url" in f.sessionStore.architect_pages["row-1"], false, "an ended link keeps no address");
});

// #14815
test("the panel hears which session a page was handed to", async () => {
  const {f, thread} = await panel();
  await send(f, thread, ALPHA);
  const row = async fields => (await states(f, fields)).states["row-1"];
  const handed = {row_id:"row-1", state:"handed", error:null, session:"helper-1"};
  assert.deepEqual(await row(listed(handed)),
    {state:"handed", error:null, now:null, title:"Alpha", origin:"https://a.test", session:"helper-1"});
  const over = {state:"ended", error:"HandoffEnded", now:null, title:"Alpha", origin:"https://a.test", session:"helper-1"};
  assert.deepEqual(await row(listed({...handed, state:"ended", error:"HandoffEnded"})), over);
  // The name stays with the reason when the broker forgets the row.
  assert.deepEqual(await row(listed()), over);
});

test("a page the broker does not know has lost its link, and a page sent meanwhile has not", async () => {
  const {f, thread} = await panel();
  await send(f, thread, ALPHA);
  const early = ask(f, {type:"panel_pages"});
  await settle();
  const question = f.sent.findLast(m => m.op === "panel_pages");
  await send(f, thread, ALPHA, 1, "row-2");
  await f.native.onMessage.fire({id:question.id, ...listed({row_id:"row-1", state:"waiting", error:null})});
  assert.deepEqual(Object.keys((await early).states), ["row-1"]);
  // The broker restarted: it knows neither.
  const after = await states(f, listed());
  assert.deepEqual(Object.values(after.states).map(s => s.error), ["PageLinkLost", "PageLinkLost"]);
});

test("a page past its 30 minutes reads as expired", async () => {
  const {f, thread} = await panel();
  await send(f, thread, ALPHA);
  f.sessionStore.architect_pages["row-1"].at -= 31 * 60000;
  assert.equal((await states(f, listed())).states["row-1"].error, "PageExpired");
});

test("whether a page can go along comes from the broker", async () => {
  const {f} = await panel();
  const cases = [[listed(), "ready"], [{ok:true, ready:false, pages:[]}, "no_session"],
    [{ok:false, error:"InvalidOperation"}, "old"], [{ok:false, error:"Other"}, "unknown"]];
  for (const [fields, pages] of cases) assert.equal((await states(f, fields)).pages, pages);
});

test("only the panel page may ask", async () => {
  const {f} = await panel();
  for (const url of ["https://a.test/", "chrome-extension://" + ID + "/setup.html"]) {
    await assert.rejects(ask(f, {type:"panel_page", window:1}, {id:ID, url}), /not claimed/);
  }
});

test("the page scripts build no markup and log nothing", async () => {
  for (const file of ["architect_page.js", "panel_page.js"]) {
    const text = await readFile(new URL("../../extension/" + file, import.meta.url), "utf8");
    for (const banned of [/innerHTML/, /outerHTML/, /insertAdjacentHTML/, /\beval\s*\(/, /new Function/, /chrome\.debugger/,
      /storage\.local/, /console\./]) assert.doesNotMatch(text, banned, file);
  }
});
