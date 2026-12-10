// jsdom has no layout; CodeMirror measures text through Range rects.
// These stubs answer empty geometry so the view can mount and update.
const empty = () => ({ x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON() {} });
if (typeof Range !== 'undefined') {
  Range.prototype.getClientRects ??= function getClientRects() { return { length: 0, item: () => null, [Symbol.iterator]: [][Symbol.iterator] }; };
  Range.prototype.getBoundingClientRect ??= empty;
}
