// #12983: where the agent works: its tab group, the working banner and the pointer at each click or type.
// Run: node --test crates/trusty-browser/tests/js/*.test.mjs
import assert from "node:assert/strict";
import test from "node:test";

import {READ, codeFixture, connectGrant} from "./fixture.mjs";

// A fake tabs.create: the new tab is 12 on `url`'s origin, in window 1.
const opens = f => {
  f.chrome.tabs.create = async ({url}) => {
    f.tabs.set(12, {doc:"doc-12", origin:new URL(url).origin, title:"New"});
    return {id:12, windowId:1};
  };
};
const read = (f, grant, tab) => f.command("page_read", {grant, tab, document:"doc-" + tab, ...READ});
const groupOf = (f, tab) => f.groups.get(f.tabs.get(tab).group);

test("the agent's tabs share one titled group per window", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  opens(f);
  const opened = await f.command("page_open_tab", {grant, url:"https://a.test/x"});
  assert.equal(opened.ok, true, JSON.stringify(opened));
  assert.deepEqual({...groupOf(f, 12)}, {id:101, windowId:1, title:"trusty-browser", color:"orange"});
  // A tab the user had open joins the same group once the agent acts on it.
  assert.equal((await read(f, grant, 7)).ok, true);
  assert.equal(f.tabs.get(7).group, 101);
  // Looking at a tab is not working in it.
  assert.equal((await f.command("page_tab", {grant, tab:8})).ok, true);
  assert.equal(f.tabs.get(8).group, undefined);
  // Another window gets its own group.
  f.tabs.get(9).window = 2;
  assert.equal((await read(f, grant, 9)).ok, true);
  assert.equal(groupOf(f, 9).windowId, 2);
  assert.deepEqual([...f.groups.values()].map(g => [g.windowId, g.title]), [[1, "trusty-browser"], [2, "trusty-browser"]]);
});

test("a group the user removed is made again and a refused grouping never fails the op", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  await read(f, grant, 7);
  // The user ungroups the tab; Chrome drops the empty group.
  f.groups.clear();
  f.tabs.get(7).group = -1;
  assert.equal((await read(f, grant, 7)).ok, true);
  assert.equal(groupOf(f, 7).title, "trusty-browser");
  // A popup window refuses grouping and a pinned tab is left pinned; both ops still succeed.
  f.tabs.get(8).windowType = "popup";
  f.tabs.get(9).pinned = true;
  for (const tab of [8, 9]) {
    assert.equal((await read(f, grant, tab)).ok, true);
    assert.equal(f.tabs.get(tab).group, undefined);
  }
  // An extension without the tabGroups permission has no chrome.tabGroups.
  delete f.chrome.tabGroups;
  f.tabs.get(7).group = -1;
  assert.equal((await read(f, grant, 7)).ok, true);
});
