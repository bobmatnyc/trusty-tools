// #12983: reads and clicks exactly under the Cancel button, with and without the marks; used in real Chromium by
// test_cancel_live.mjs and on a stand-in page by tests/js/cancel_under.test.mjs, which shows that the check fails when
// the look past the marks is taken out. Every script here runs in the extension's worker through `run(script, arg)`.
import assert from "node:assert/strict";

export const ASK = `async req => {
  const ask = {id:1, email:"qa@example.org", grant:"g", ...req};
  try { return await __qa.command(ask); } catch (error) { return __qa.failure(ask, error); }
}`;
// Turns the marks off (true) and on; the tab's own are taken away.
export const HIDE = `async off => {
  globalThis.__working ??= TrustyControlIndicator.working;
  TrustyControlIndicator.working = off ? async () => {} : __working;
  if (off) await TrustyControlIndicator.clearAll();
}`;
// The button's box and style, which only the extension's world can reach. `onTop`: a press at its middle reaches it;
//   `home`: what holds the marks; `next`: the page's element under that point.
export const BUTTON = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => {
  const host = globalThis.trustyOverlay?.host;
  if (!host) return null;
  const button = chrome.dom.openOrClosedShadowRoot(host).querySelector("button");
  const box = button.getBoundingClientRect(), css = getComputedStyle(button), root = host.getRootNode();
  const x = box.left + box.width / 2, y = box.top + box.height / 2, under = root.elementsFromPoint?.(x, y) ?? [];
  return {x, y, left:box.left, top:box.top, width:box.width, height:box.height, pointer:css.pointerEvents,
    background:css.backgroundColor, onTop:under[0] === host, next:under.find(e => e !== host)?.id ?? null,
    home:host.parentNode?.id || host.parentNode?.localName || null};
}}))[0].result`;
// Puts the page's element `id`, 12 by 8 CSS pixels, with its middle at `x`, `y`, and every other target away.
export const PLACE = `async ({tab, id, x, y}) => { await chrome.scripting.executeScript({target:{tabId:tab}, args:[id, x, y],
  func:(id, x, y) => {
    for (const target of document.querySelectorAll("[data-target]")) {
      const here = target.id === id;
      Object.assign(target.style, {position:"fixed", boxSizing:"border-box", width:"12px", height:"8px", padding:"0", border:"0",
        left:(here ? x - 6 : 20) + "px", top:(here ? y - 4 : 200) + "px"});
    }
  }}); }`;
// What the page saw since the last call: whether each click was trusted, and the field's text, which is emptied.
export const SEEN = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => {
  const field = document.getElementById("field"), out = {clicks:document.body.dataset.clicks || "", text:field.value};
  document.body.dataset.clicks = "";
  field.value = "";
  document.activeElement?.blur();
  return out;
}}))[0].result`;

// Why: a target that only touches the strip under the banner proves nothing, since only the button takes the hit (#12983).
// What: per op, measures the button, puts the page's target under its middle and runs the op; then does the same at
//   the same spots without the marks. Both rounds must agree in every answer and in what the page saw, every click
//   must have arrived, and the tab must not be cancelled. Returns the answers.
export async function underButton({run, tab, document, zoom = 1}) {
  const base = {tab, document}, spots = {}, rounds = [];
  const ask = async (op, fields) => {
    const {id, ...reply} = await run(ASK, {op, ...base, ...fields});
    delete reply.result?.text_marker; // #14812: a new random value for each read.
    return reply;
  };
  const find = {role:"button", name:"Under Cancel", text:null, within_ref:null, limit:5};
  for (const off of [false, true]) {
    await run(HIDE, off);
    await run(PLACE, {tab, id:null, x:0, y:0});
    await run(SEEN, tab); // Nothing clicked, typed or focused: both rounds start the same.
    const shot = await ask("page_screenshot", {});
    assert.equal(shot.ok, true, JSON.stringify(shot).slice(0, 300));
    const {metrics} = shot.result, answers = {};
    assert.equal(metrics.zoom, zoom);
    let ref = null;
    const steps = [
      ["read", "target", () => ask("page_read", {scope_ref:null, max_chars:50000, viewport_only:false, include_text:true})],
      ["find", "target", () => ask("page_find", find)],
      ["click", "target", () => ask("page_click", {ref, dialog:"dismiss"})],
      ["click_at", "target", ({x, y}) => ask("page_click_at", {x, y, metrics, dialog:"dismiss"})],
      ["type_at", "field", ({x, y}) => ask("page_type_at", {x, y, metrics, dialog:"dismiss", text:"typed"})],
    ];
    for (const [name, target, act] of steps) {
      if (!off) spots[name] = await run(BUTTON, tab);
      const {x, y} = spots[name];
      await run(PLACE, {tab, id:target, x, y});
      if (!off) {
        // The target's middle is the button's middle, and a press there would reach the button first.
        const now = await run(BUTTON, tab);
        assert.deepEqual([now.x, now.y, now.onTop, now.next], [x, y, true, target], `${name}: not under the button`);
        assert.ok(now.width >= 30 && now.height >= 10, JSON.stringify(now));
      }
      answers[name] = await act({x, y});
      assert.equal(answers[name].ok, true, `${name} ${off ? "without" : "under"} the marks: ${JSON.stringify(answers[name])}`);
      if (name === "find") ref = answers.find.result.matches[0]?.ref;
    }
    answers.seen = await run(SEEN, tab);
    assert.deepEqual(answers.seen, {clicks:"target,target,field,", text:"typed"}, "the page did not get each click");
    answers.shot = shot.result.data;
    rounds.push(answers);
  }
  await run(HIDE, false);
  assert.deepEqual(rounds[0], rounds[1]);
  assert.equal(rounds[0].read.result.elements.find(e => e.name === "Under Cancel").covered, undefined);
  assert.equal(await run("tab => TrustyCancel.blocked(tab)", tab), false, "the agent's click pressed Cancel");
  return rounds[0];
}
