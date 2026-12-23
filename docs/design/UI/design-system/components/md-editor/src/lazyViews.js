// Lazy, capped read views for long documents (#13102 AC10).

/**
 * Mount a view for each observed element while it is near the viewport.
 *
 * Why: a 500-block document with one CodeMirror view per block would build
 * 500 editors at open; only the blocks near the viewport need one.
 * What: an IntersectionObserver calls `mount(el)` when `el` comes within
 * `rootMargin` of the viewport; `mount` answers a handle with `destroy()`, or
 * null to skip. After each batch, views beyond `cap` are destroyed, oldest
 * off-screen first, then oldest on-screen, so the live count never exceeds
 * `cap`. `unmount(el)` is called after a view is destroyed. A throw from
 * `mount` is logged and leaves the element unmounted. Without an
 * IntersectionObserver nothing mounts (`supported` is false) and the
 * consumer's plain text stays.
 * Test: `lazyViews.test.js`.
 * @param {object} o
 * @param {(el: Element) => ({destroy: () => void} | null)} o.mount
 * @param {(el: Element) => void} [o.unmount]
 * @param {number} [o.cap] Most live views at once; default 40.
 * @param {string} [o.rootMargin] Default "200px".
 * @param {typeof IntersectionObserver} [o.Observer] Injected for tests.
 */
export function createLazyViews({ mount, unmount = () => {}, cap = 40, rootMargin = '200px', Observer = globalThis.IntersectionObserver }) {
  if (!Number.isInteger(cap) || cap < 1) throw new RangeError('createLazyViews: cap must be a positive integer');
  const live = new Map(); // element -> handle, oldest first
  const visible = new Set();
  if (typeof Observer !== 'function') {
    return { supported: false, observe() {}, unobserve() {}, liveCount: () => 0, destroy() {} };
  }
  const drop = (el) => {
    const h = live.get(el);
    live.delete(el);
    h.destroy();
    unmount(el);
  };
  const evict = () => {
    for (const el of [...live.keys()]) if (live.size > cap && !visible.has(el)) drop(el);
    for (const el of [...live.keys()]) if (live.size > cap) drop(el);
  };
  const io = new Observer((entries) => {
    for (const e of entries) {
      if (!e.isIntersecting) { visible.delete(e.target); continue; }
      visible.add(e.target);
      if (live.has(e.target)) continue;
      try {
        const h = mount(e.target);
        if (h) live.set(e.target, h);
      } catch (err) {
        console.error('md-editor: read view failed to mount; plain text stays:', err);
      }
    }
    evict();
  }, { rootMargin });
  return {
    supported: true,
    observe: (el) => io.observe(el),
    unobserve(el) {
      io.unobserve(el);
      visible.delete(el);
      if (live.has(el)) drop(el);
    },
    liveCount: () => live.size,
    destroy() {
      io.disconnect();
      for (const el of [...live.keys()]) drop(el);
      visible.clear();
    },
  };
}
