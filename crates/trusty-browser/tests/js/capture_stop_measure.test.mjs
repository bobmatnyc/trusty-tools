// #12983: the measurement of tests/extension/test_capture_stop_live.mjs, without a browser: which samples count, and
// the script it runs in the worker, here on the shipped worker over the fake Chrome with real timers.
// Run: node --test crates/trusty-browser/tests/js/capture_stop_measure.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import vm from "node:vm";
import {MEASURE, TRIES, judge, measured, orderly} from "../extension/lib/capture_stop.mjs";
import {OPEN} from "../extension/lib/chromium.mjs";
import {codeFixture} from "./fixture.mjs";

const sample = {ms:900, error:null, silent:true, late:0};
test("a miss counts unless the worker stood still, and a page that answered proves nothing", async () => {
  assert.equal(judge(sample), "ok");
  assert.equal(judge({...sample, late:900}), "ok");
  assert.equal(judge({...sample, ms:2000}), "failed");
  assert.equal(judge({...sample, error:"DebuggerBusy"}), "failed");
  assert.equal(judge({...sample, ms:2300, late:251}), "void");
  assert.equal(judge({...sample, silent:false}), "void");
  let taken = 0;
  await assert.rejects(measured(async () => { taken += 1; return {...sample, silent:false}; }), /no measurement counts/);
  assert.equal(taken, TRIES);
  await assert.rejects(measured(async () => ({...sample, ms:2100})), /not free within 2000 ms/);
  const late = [{...sample, ms:2300, late:400}, sample];
  assert.equal(await measured(async () => late.shift()), sample);
});

test("the order of the commands after a stop is judged", () => {
  assert.equal(orderly({sent:["Page.stopLoading", "Fetch.disable"], all:["Page.stopLoading", "Fetch.disable"]}, true), true);
  assert.equal(orderly({sent:["Fetch.disable", "Page.stopLoading"], all:["Fetch.disable", "Page.stopLoading"]}, true), false);
  assert.equal(orderly({sent:["Fetch.disable"], all:["Fetch.disable"]}, true), false);
  assert.equal(orderly({sent:["Network.disable"], all:["Network.disable"]}, false), true);
  assert.equal(orderly({sent:["Page.stopLoading", "Fetch.disable", "Page.reload"], all:["Page.stopLoading", "Fetch.disable", "Page.reload"]}, true), false);
});

test("the worker's script measures a stop in each phase it is used for", {timeout:60000}, async () => {
  for (const [stop, ask] of [["cancel", {at:null, reload:false}], ["grant", {at:"Network.enable", reload:false}],
    ["cancel", {at:"Page.getFrameTree", reload:true}], ["link", {at:"Page.reload", reload:true}],
    ["grant", {withhold:"Fetch.failRequest", at:null, reload:true}],
    ["cancel", {at:null, read:true}], ["cancel", {at:"Runtime.enable", read:true}]]) {
    const f = await codeFixture(), {debugger:api, scripting, tabs} = f.chrome, why = JSON.stringify([stop, ask]);
    let busy = false;
    f.tabs.get(7).activeTab = true;
    f.ctx.navigator = {userAgent:"Mozilla/5.0 Chrome/148.0.0.0 Safari/537.36"};
    // The worker connects again for good, so its timers end with the case.
    const timers = new Set();
    Object.assign(f.ctx, {clearTimeout, performance, setTimeout:(...args) => {
      const timer = setTimeout(...args);
      timers.add(timer);
      return timer;
    }});
    api.onDetach = {addListener() {}, removeListener() {}};
    tabs.create = async () => ({id:7});
    const inject = scripting.executeScript, send = api.sendCommand;
    scripting.executeScript = async props => {
      if (props.func.name === "pageSpin") busy = true;
      const hits = await inject(props);
      return props.func.name === "func" ? [{...hits[0], result:["visible", ""]}] : hits;
    };
    api.sendCommand = async (target, method, params) => {
      const answer = await send(target, method, params);
      if (method === "Page.reload") {
        api.onEvent.fire({tabId:7}, "Page.frameStartedNavigating", {frameId:"F1", loaderId:"L", navigationType:"reload"});
        if (!busy) api.onEvent.fire({tabId:7}, "Fetch.requestPaused", {requestId:"R", networkId:"L", frameId:"F1", request:{method:"POST"}});
      }
      return busy ? new Promise(() => {}) : answer;
    };
    const run = (source, arg) => vm.runInContext(`(${source})(${JSON.stringify(arg)})`, f.ctx);
    const {tab} = await run(OPEN, "https://a.test/");
    const got = await run(MEASURE, {tab, stop, busy:100, withhold:null, ...ask});
    f.ctx.setTimeout = () => 0;
    timers.forEach(clearTimeout);
    assert.equal(judge(got), "ok", `${why}: ${JSON.stringify(got)}`);
    assert.ok(got.ms > 700, `${why}: the capture did not wait: ${JSON.stringify(got)}`);
    assert.ok(orderly(got, ask.withhold || ask.at === "Page.reload"), `${why}: ${got.all}`);
    assert.equal(got.reply.ok, false, why);
  }
});
