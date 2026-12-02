// The action popup's refusal text (#12436): setup.js runs in a vm against a minimal fake DOM.
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const source = await readFile(new URL("../../extension/setup.js", import.meta.url), "utf8");

function element() {
  return {hidden:false, disabled:false, textContent:"", style:{setProperty(){}, removeProperty(){}},
    querySelectorAll:() => [], addEventListener(){}, replaceChildren(){}};
}

function popup() {
  const elements = new Map();
  const listeners = {addEventListener(){}};
  const ctx = vm.createContext({
    document:{getElementById:id => elements.get(id) ?? elements.set(id, element()).get(id),
      addEventListener(){}, documentElement:listeners},
    matchMedia:() => ({matches:false, addEventListener(){}}), addEventListener(){},
    // `load()` asks for status; a reply that never comes keeps the test on errorMessage alone.
    chrome:{runtime:{sendMessage:() => new Promise(() => {})}, permissions:{}},
  });
  ctx.window = ctx;
  vm.runInContext(source, ctx);
  return ctx;
}

const refusal = reason => Object.assign(new Error("Unauthorized"), {reason});

test("a parent-not-chrome refusal tells the owner to relaunch Chrome", () => {
  const text = popup().errorMessage(refusal("host_parent_not_chrome"));
  assert.match(text, /relaunch Chrome/);
  assert.match(text, /Google Chrome from \/Applications/);
  assert.match(text, /\(host_parent_not_chrome\)$/);
});

test("other refusal reasons keep the reason code text", () => {
  const ctx = popup();
  assert.equal(ctx.errorMessage(refusal("host_codesign")), "Unauthorized (host_codesign)");
  assert.equal(ctx.errorMessage(refusal("constructor")), "Unauthorized (constructor)");
  assert.equal(ctx.errorMessage(new Error("AuditUnavailable")), "AuditUnavailable");
});
