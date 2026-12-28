// #14068: the Memory view, driven through the page over a fake console.
import { afterEach, beforeEach, expect, test } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import App from './App.svelte';
import { UNREACHABLE_TEXT, createApi } from './lib/api.js';
import { fakeConsole, memoryBody } from './lib/fake.js';

let target;
let app;

beforeEach(() => {
  target = document.createElement('div');
  document.body.appendChild(target);
});

afterEach(() => {
  if (app) unmount(app);
  app = null;
  target.remove();
});

async function settle() {
  for (let i = 0; i < 10; i += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    flushSync();
  }
}

const q = (id) => target.querySelector(`[data-testid="${id}"]`);
const texts = (id) => [...target.querySelectorAll(`[data-testid="${id}"]`)].map((el) => el.textContent.trim());
const click = async (selector) => {
  target.querySelector(selector).click();
  await settle();
};
const instance = (id) => `[data-testid="instance"][data-id="${id}"]`;
const drawer = (id) => `[data-testid="drawer"][data-id="${id}"]`;

/** Mount the page, let it load, and open Memory. */
async function openMemory(overrides) {
  const fake = fakeConsole(overrides);
  app = mount(App, { target, props: { api: createApi(fake.fetchImpl) } });
  await settle();
  await click('[data-testid="view-memory"]');
  return fake;
}

test('lists the drawers and opens one by id as text', async () => {
  const content = '<b>bold</b> fact';
  const fake = await openMemory({ drawer: () => [200, { drawer: { drawer_id: 'd2', content, tags: [] } }] });
  expect(texts('drawer-preview')).toEqual(['cto d1 preview', 'cto d2 preview']);
  expect(q('memory-truncated')).toBeNull();
  await click(drawer('d2'));
  expect(q('drawer-content').textContent).toBe(content);
  expect(fake.calls.at(-1)).toMatchObject({ route: 'drawer', id: 'cto', pid: 'd2', method: 'GET' });
  await click(drawer('d2'));
  expect(q('drawer-content')).toBeNull();
});

test('an empty memory and a cut list say so', async () => {
  await openMemory({
    memory: ({ id }) => [200, id === 'cto' ? memoryBody(id, { state: 'empty', drawers: [] }) : memoryBody(id, { state: 'truncated' })],
  });
  expect(q('memory-empty')).not.toBeNull();
  await click(instance('izzie'));
  expect(q('memory-empty')).toBeNull();
  expect(q('memory-truncated').textContent).toContain('there are more');
  expect(texts('drawer-preview')).toHaveLength(2);
});

test.each([
  [404, { error: 'no palace yet', kind: 'palace_missing' }, 'no palace yet (palace_missing)'],
  [409, { error: 'not its own', kind: 'palace_refused' }, 'not its own (palace_refused)'],
  [503, { error: 'no answer', kind: 'unavailable' }, 'no answer (unavailable)'],
  [504, { error: 'too slow', kind: 'timeout' }, 'too slow (timeout)'],
  [403, { error: 'needs the owner' }, 'needs the owner'],
  [0, {}, UNREACHABLE_TEXT],
  [200, {}, "the console's memory answer could not be read"],
])('a %i list answer %j is an error, never an empty memory', async (status, body, line) => {
  await openMemory({ memory: () => [status, body] });
  expect(texts('memory-error')).toEqual([line]);
  expect(q('memory-empty')).toBeNull();
  expect(q('drawer')).toBeNull();
});

test('a failed open shows its error and keeps the list', async () => {
  await openMemory({ drawer: () => [404, { error: 'no such drawer', kind: 'not_found' }] });
  await click(drawer('d1'));
  expect(texts('drawer-error')).toEqual(['no such drawer (not_found)']);
  expect(texts('drawer-preview')).toHaveLength(2);
});

test('late answers for a drawer or an instance no longer selected are dropped', async () => {
  const fake = await openMemory();
  const releaseDrawer = fake.hold('drawer');
  await click(drawer('d1'));
  await click(drawer('d2'));
  releaseDrawer();
  await settle();
  expect(texts('drawer-content')).toEqual(['full text of d2']);

  const releaseIzzie = fake.hold('memory');
  await click(instance('izzie'));
  await click(instance('cto'));
  releaseIzzie();
  await settle();
  expect(texts('drawer-preview')).toEqual(['cto d1 preview', 'cto d2 preview']);
});
