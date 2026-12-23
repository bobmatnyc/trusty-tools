// jsdom has no layout; CodeMirror measures text through Range rects.
// These stubs answer empty geometry so the view can mount and update.
const empty = () => ({ x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON() {} });
if (typeof Range !== 'undefined') {
  Range.prototype.getClientRects ??= function getClientRects() { return { length: 0, item: () => null, [Symbol.iterator]: [][Symbol.iterator] }; };
  Range.prototype.getBoundingClientRect ??= empty;
}

// jsdom has no MathMLElement, so a MathML node has no `style`; browsers give
// it one (ElementCSSInlineStyle). temml sets `style.display` on display math.
// This stand-in writes each property into the `style` attribute.
if (typeof Element !== 'undefined' && !('style' in Element.prototype)) {
  const styles = new WeakMap();
  Object.defineProperty(Element.prototype, 'style', {
    configurable: true,
    get() {
      if (!styles.has(this)) {
        const el = this, props = {};
        styles.set(this, new Proxy(props, { set(o, k, v) {
          o[k] = v;
          el.setAttribute('style', Object.entries(o).map(([a, b]) => `${a}: ${b}`).join('; '));
          return true;
        } }));
      }
      return styles.get(this);
    },
  });
}
