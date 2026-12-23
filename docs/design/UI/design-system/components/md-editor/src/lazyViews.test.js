import { describe, expect, it, vi } from 'vitest';
import { createLazyViews } from './lazyViews.js';
import { createMdEditor } from './mdEditor.js';

// A stand-in IntersectionObserver the test drives by hand.
function fakeObserver() {
  const made = [];
  class FakeIO {
    constructor(cb, opts) { this.cb = cb; this.opts = opts; this.els = new Set(); made.push(this); }
    observe(el) { this.els.add(el); }
    unobserve(el) { this.els.delete(el); }
    disconnect() { this.els.clear(); }
    fire(entries) { this.cb(entries.map(([target, isIntersecting]) => ({ target, isIntersecting }))); }
  }
  return { FakeIO, io: () => made[0] };
}

function blocks(n) {
  return Array.from({ length: n }, (_, i) => {
    const el = document.createElement('div');
    el.dataset.text = `Block ${i} with **bold**`;
    document.body.appendChild(el);
    return el;
  });
}

describe('createLazyViews', () => {
  it('mounts a read-only CodeMirror view only when a block comes into view', () => {
    const { FakeIO, io } = fakeObserver();
    const [a, b] = blocks(2);
    const lazy = createLazyViews({
      Observer: FakeIO,
      mount: (el) => createMdEditor(el, { value: el.dataset.text, readonly: true }),
    });
    lazy.observe(a);
    lazy.observe(b);
    expect(document.querySelectorAll('.cm-editor').length).toBe(0);
    io().fire([[a, true]]);
    expect(a.querySelector('.cm-editor .cm-content').getAttribute('contenteditable')).toBe('false');
    expect(b.querySelector('.cm-editor')).toBeNull();
    expect(lazy.liveCount()).toBe(1);
    lazy.destroy();
    expect(document.querySelectorAll('.cm-editor').length).toBe(0);
    document.body.replaceChildren();
  });

  it('keeps at most `cap` live views over 500 blocks, evicting off-screen views first', () => {
    const { FakeIO, io } = fakeObserver();
    const els = blocks(500);
    const unmount = vi.fn();
    const lazy = createLazyViews({ Observer: FakeIO, cap: 10, unmount, mount: () => ({ destroy: vi.fn() }) });
    els.forEach(lazy.observe);
    for (let i = 0; i < 500; i += 5) {
      const prev = i ? els.slice(i - 5, i).map((el) => [el, false]) : [];
      io().fire([...prev, ...els.slice(i, i + 5).map((el) => [el, true])]);
      expect(lazy.liveCount()).toBeLessThanOrEqual(10);
    }
    expect(lazy.liveCount()).toBe(10);
    expect(unmount).toHaveBeenCalledTimes(490);
    expect(unmount).not.toHaveBeenCalledWith(els[499]); // on screen, kept
    io().fire(els.slice(0, 12).map((el) => [el, true])); // 12 on screen at once: hard cap still holds
    expect(lazy.liveCount()).toBe(10);
    lazy.destroy();
    document.body.replaceChildren();
  });

  it('a throwing mount leaves the element unmounted and is logged', () => {
    const { FakeIO, io } = fakeObserver();
    const [a] = blocks(1);
    const err = vi.spyOn(console, 'error').mockImplementation(() => {});
    const lazy = createLazyViews({ Observer: FakeIO, mount: () => { throw new Error('no'); } });
    lazy.observe(a);
    io().fire([[a, true]]);
    expect(lazy.liveCount()).toBe(0);
    expect(err).toHaveBeenCalledTimes(1);
    err.mockRestore();
    document.body.replaceChildren();
  });

  it('without IntersectionObserver nothing mounts; a bad cap is refused', () => {
    const mount = vi.fn();
    const lazy = createLazyViews({ Observer: undefined, mount });
    lazy.observe(document.createElement('div'));
    expect(lazy.supported).toBe(false);
    expect(mount).not.toHaveBeenCalled();
    expect(() => createLazyViews({ mount, cap: 0 })).toThrow(RangeError);
  });
});
