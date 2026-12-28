// #12983: a stand-in page with one element of the page and our marks over it, for the checks that pages.js and
// pages_read.js inject. `page.shown` says whether the marks are drawn; a hit test then meets their host first inside
// `page.button`, or everywhere when that is null, and the element inside `page.box`.
// `slotted`: the marks are in a shadow root of the page, whose host then takes the hit, and the element is slotted there.
import vm from "node:vm";

export function underOverlay(shown, slotted = false) {
  const host = {id:"host", contains:n => n === host}, around = {id:"around", contains:n => n === around}, top = slotted ? around : host, clicks = [];
  const page = {shown, button:null, box:{left:300, top:6, width:200, height:24}, clicks, host};
  const inBox = (box, x, y) => x === undefined || (x >= box.left && x < box.left + box.width && y >= box.top && y < box.top + box.height);
  const document = {activeElement:null,
    elementsFromPoint:(x, y) => [...(page.shown && (!page.button || inBox(page.button, x, y)) ? [top] : []),
      ...(inBox(page.box, x, y) ? [el] : []), body],
    elementFromPoint:(x, y) => document.elementsFromPoint(x, y)[0]};
  const view = {origin:"https://a.test", innerWidth:800, innerHeight:600, frameElement:null, document,
    getComputedStyle:() => ({paddingLeft:"0px", paddingTop:"0px"})};
  document.defaultView = view;
  const make = (localName, parent) => {
    const n = {nodeType:1, localName, type:"text", ownerDocument:document, parentNode:parent, parentElement:parent,
      isConnected:true, isContentEditable:false, getAttribute:() => null, getRootNode:() => document,
      contains:x => x === n, scrollIntoView(){}, click:() => clicks.push(localName), closest:() => null,
      getBoundingClientRect:() => ({...page.box, right:page.box.left + page.box.width, bottom:page.box.top + page.box.height})};
    return n;
  };
  const body = make("body", null), el = make("input", body);
  document.activeElement = el;
  const world = {document, location:{href:"https://a.test/"}, innerWidth:800, innerHeight:600,
    get trustyOverlay() { return page.shown ? {host, at:(root, x, y) => root?.elementsFromPoint(x, y).find(e => e !== top)} : null; }, __trustyBrowserRefs:{resolve:() => el}, Number};
  world.globalThis = world;
  return Object.assign(page, {world, el, document, run:(func, args) => vm.runInNewContext(`(${func})(...args)`, {...world, args})});
}
