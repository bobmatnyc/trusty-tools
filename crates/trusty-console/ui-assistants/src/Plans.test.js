// #12866: the Scheduled Tasks view, driven through the page over a fake
// console that answers in the JSON shape of the #12865 plan routes.
import { afterEach, beforeEach, describe, expect, test } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import App from './App.svelte';
import { UNREACHABLE_TEXT, createApi } from './lib/api.js';
import { fakeConsole } from './lib/fake.js';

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
const all = (id) => [...target.querySelectorAll(`[data-testid="${id}"]`)];
const texts = (id) => all(id).map((el) => el.textContent.trim());
const row = (pid) => target.querySelector(`[data-testid="plan"][data-id="${pid}"]`);
const inRow = (pid, id) => row(pid)?.querySelector(`[data-testid="${id}"]`) ?? null;
const instance = (id) => target.querySelector(`[data-testid="instance"][data-id="${id}"]`);
const lines = (id) => [...q(id).querySelectorAll('p')].map((p) => p.textContent);
const ZONE = Intl.DateTimeFormat().resolvedOptions().timeZone;

/** Mount the page, let it load, and open Scheduled Tasks. */
async function openPlans(overrides) {
  const fake = fakeConsole(overrides);
  app = mount(App, { target, props: { api: createApi(fake.fetchImpl) } });
  await settle();
  q('view-plans').click();
  await settle();
  return fake;
}

function set(id, value) {
  const el = q(id);
  el.value = String(value);
  el.dispatchEvent(new Event('input', { bubbles: true }));
  el.dispatchEvent(new Event('change', { bubbles: true }));
  flushSync();
}

function submit() {
  q('plan-form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  flushSync();
}

const creates = (fake) => fake.calls.filter((c) => c.route === 'plan-create');
const lists = (fake) => fake.calls.filter((c) => c.route === 'plans');

describe('menu entry', () => {
  test('Scheduled Tasks opens the plans view and only then fetches the list', async () => {
    const fake = fakeConsole();
    app = mount(App, { target, props: { api: createApi(fake.fetchImpl) } });
    await settle();
    expect(q('view-plans').textContent.trim()).toBe('Scheduled Tasks');
    expect(lists(fake)).toHaveLength(0);
    q('view-plans').click();
    await settle();
    expect(lists(fake)).toHaveLength(1);
    expect(lists(fake)[0].id).toBe('cto');
    expect(q('view-plans').getAttribute('aria-current')).toBe('page');
    expect(q('ask-form')).toBeNull();
    q('view-ask').click();
    await settle();
    expect(q('ask-form')).not.toBeNull();
    expect(q('plan-form')).toBeNull();
  });

  test('with no instance selected the view says so and sends no request', async () => {
    const fake = await openPlans({ list: () => [200, { instances: [] }] });
    expect(q('plans-pick').textContent).toContain('Choose an assistant instance');
    expect(fake.calls.filter((c) => c.route.startsWith('plan'))).toHaveLength(0);
    expect(q('plan-form')).toBeNull();
  });
});

describe('plan list', () => {
  test('shows title, next run, cadence, zone and state of each plan', async () => {
    await openPlans();
    expect(all('plan').map((r) => r.dataset.id)).toEqual(['a1b2c3d4e5f6', 'b2c3d4e5f6a1']);
    expect(texts('plan-title')).toEqual(['Monthly report', 'Weekly check']);
    expect(texts('plan-next')).toEqual(['2027-01-01T09:00:00-05:00', 'none']);
    expect(texts('plan-cadence')).toEqual(['monthly on day 1 at 09:00', 'weekly on Monday at 08:30']);
    expect(texts('plan-tz')).toEqual(['America/New_York', 'Europe/Berlin']);
    expect(texts('plan-state')).toEqual(['active', 'paused']);
  });

  test('an instance with no plans shows the empty state', async () => {
    await openPlans();
    instance('izzie').click();
    await settle();
    expect(q('no-plans').textContent).toContain('No scheduled tasks');
    expect(all('plan')).toHaveLength(0);
  });

  test('a late list for an instance no longer selected is dropped', async () => {
    const fake = await openPlans();
    const releaseIzzie = fake.hold('plans');
    const releaseCto = fake.hold('plans');
    instance('izzie').click();
    await settle();
    instance('cto').click();
    await settle();
    releaseCto();
    await settle();
    releaseIzzie();
    await settle();
    expect(texts('plan-title')).toEqual(['Monthly report', 'Weekly check']);
    expect(q('no-plans')).toBeNull();
  });

  test('a title or instruction holding HTML renders as text', async () => {
    const evil = '<img src=x onerror="window.__pwned=1"><b>bold</b>';
    await openPlans({
      plans: () => [200, { plans: [{ id: 'x1', title: evil, instruction: evil, state: 'active', cadence: 'hourly at :00', tz: 'UTC', next_run_local: null }] }],
    });
    expect(texts('plan-title')).toEqual([evil]);
    expect(inRow('x1', 'plan-instruction-text').textContent).toBe(evil);
    expect(target.querySelector('img')).toBeNull();
    expect(target.querySelector('b')).toBeNull();
  });

  test('a list failure shows the console error', async () => {
    await openPlans({ plans: () => [503, { error: 'the ta binary was not found beside the console or on PATH', kind: 'ta_missing', instance: 'cto' }] });
    expect(lines('plans-error')).toEqual(['the ta binary was not found beside the console or on PATH (ta_missing)']);
  });
});

describe('create form', () => {
  test('submit is disabled until the instruction has text', async () => {
    await openPlans();
    set('plan-repeat', 'hourly');
    expect(q('plan-create').disabled).toBe(true);
    set('plan-instruction', '   ');
    expect(q('plan-create').disabled).toBe(true);
    set('plan-instruction', 'Summarize the inbox');
    expect(q('plan-create').disabled).toBe(false);
  });

  test('a once plan sends the local date and time and the browser zone', async () => {
    const fake = await openPlans();
    set('plan-instruction', 'Send the reminder');
    set('plan-title-input', 'Reminder');
    set('plan-repeat', 'once');
    set('plan-once-at', '2027-03-04T15:30');
    submit();
    await settle();
    expect(creates(fake)).toHaveLength(1);
    expect(creates(fake)[0].body).toEqual({
      instruction: 'Send the reminder',
      title: 'Reminder',
      tz: ZONE,
      rule: { kind: 'once', at: '2027-03-04T15:30' },
    });
  });

  // [repeat, fields to set, the rule sent]
  const rules = [
    ['every N minutes', 'every', [['plan-every-n', 15], ['plan-every-unit', 'minutes']], { kind: 'every', secs: 900 }],
    ['every N hours', 'every', [['plan-every-n', 2], ['plan-every-unit', 'hours']], { kind: 'every', secs: 7200 }],
    ['hourly', 'hourly', [], { kind: 'hourly' }],
    ['daily', 'daily', [['plan-at', '07:45']], { kind: 'daily', at: '07:45' }],
    ['weekly', 'weekly', [['plan-weekday', 'fri'], ['plan-at', '17:00']], { kind: 'weekly', weekday: 'fri', at: '17:00' }],
    ['monthly on day N', 'monthly', [['plan-day', 15], ['plan-at', '10:00']], { kind: 'monthly', day: 15, at: '10:00' }],
    ['first of each month', 'first', [['plan-at', '09:00']], { kind: 'monthly', day: 1, at: '09:00' }],
  ];
  test.each(rules)('%s sends its rule and the browser zone', async (_name, repeat, fields, rule) => {
    const fake = await openPlans();
    set('plan-instruction', 'Do the thing');
    set('plan-repeat', repeat);
    for (const [id, value] of fields) set(id, value);
    submit();
    await settle();
    expect(creates(fake)).toHaveLength(1);
    const body = creates(fake)[0].body;
    expect(body.rule).toEqual(rule);
    expect(body.tz).toBe(ZONE);
    expect(typeof body.tz).toBe('string');
    expect(body.tz.length).toBeGreaterThan(0);
    // A blank title is left to `ta`, which uses the instruction's first line.
    expect(Object.keys(body).sort()).toEqual(['instruction', 'rule', 'tz']);
  });

  test('the first-of-month choice names itself in the form', async () => {
    await openPlans();
    set('plan-repeat', 'first');
    expect(q('plan-form').textContent).toContain('first of each month');
  });

  test.each([
    ['zero', 0],
    ['a fraction of a minute', 0.5],
    ['a negative count', -3],
  ])('every N refuses %s on the client', async (_name, n) => {
    const fake = await openPlans();
    set('plan-instruction', 'Ping');
    set('plan-repeat', 'every');
    set('plan-every-unit', 'minutes');
    set('plan-every-n', n);
    expect(q('plan-create').disabled).toBe(true);
    submit();
    await settle();
    expect(creates(fake)).toHaveLength(0);
  });

  test('a created plan reloads the list and clears the form', async () => {
    const fake = await openPlans();
    set('plan-instruction', 'Water the plants');
    set('plan-title-input', 'Plants');
    set('plan-repeat', 'daily');
    set('plan-at', '06:00');
    submit();
    await settle();
    expect(lists(fake)).toHaveLength(2);
    expect(texts('plan-title')).toEqual(['Monthly report', 'Weekly check', 'Plants']);
    expect(texts('plan-cadence').at(-1)).toBe('daily at 06:00');
    expect(q('plan-instruction').value).toBe('');
    expect(q('plan-title-input').value).toBe('');
    expect(q('plan-create').disabled).toBe(true);
  });

  test('a 400 refusal shows the CLI message and keeps the form', async () => {
    const message = 'invalid rule: time `25:00`: give HH:MM';
    await openPlans({ 'plan-create': () => [400, { error: message, kind: 'refused', instance: 'cto' }] });
    set('plan-instruction', 'Keep me');
    set('plan-repeat', 'hourly');
    submit();
    await settle();
    expect(lines('plan-form-error')).toEqual([`${message} (refused)`]);
    expect(q('plan-instruction').value).toBe('Keep me');
    expect(q('plan-create').disabled).toBe(false);
  });

  test('a 503 shows the console message', async () => {
    const message = 'the ta binary was not found beside the console or on PATH';
    await openPlans({ 'plan-create': () => [503, { error: message, kind: 'ta_missing', instance: 'cto' }] });
    set('plan-instruction', 'x');
    set('plan-repeat', 'hourly');
    submit();
    await settle();
    expect(lines('plan-form-error')).toEqual([`${message} (ta_missing)`]);
  });

  test('a network failure shows the unreachable text', async () => {
    await openPlans({ 'plan-create': () => [0, {}] });
    set('plan-instruction', 'x');
    set('plan-repeat', 'hourly');
    submit();
    await settle();
    expect(lines('plan-form-error')).toEqual([UNREACHABLE_TEXT]);
  });
});

describe('plan actions', () => {
  test('pause shows on an active plan and resume on a paused one', async () => {
    await openPlans();
    expect(inRow('a1b2c3d4e5f6', 'plan-pause')).not.toBeNull();
    expect(inRow('a1b2c3d4e5f6', 'plan-resume')).toBeNull();
    expect(inRow('b2c3d4e5f6a1', 'plan-resume')).not.toBeNull();
    expect(inRow('b2c3d4e5f6a1', 'plan-pause')).toBeNull();
  });

  test('pause then resume act on the plan and follow its state', async () => {
    const fake = await openPlans();
    inRow('a1b2c3d4e5f6', 'plan-pause').click();
    await settle();
    expect(fake.calls.filter((c) => c.route === 'plan-pause').map((c) => [c.id, c.pid])).toEqual([['cto', 'a1b2c3d4e5f6']]);
    expect(inRow('a1b2c3d4e5f6', 'plan-state').textContent.trim()).toBe('paused');
    expect(inRow('a1b2c3d4e5f6', 'plan-resume')).not.toBeNull();
    inRow('a1b2c3d4e5f6', 'plan-resume').click();
    await settle();
    expect(fake.calls.filter((c) => c.route === 'plan-resume').map((c) => c.pid)).toEqual(['a1b2c3d4e5f6']);
    expect(inRow('a1b2c3d4e5f6', 'plan-state').textContent.trim()).toBe('active');
    expect(inRow('a1b2c3d4e5f6', 'plan-pause')).not.toBeNull();
  });

  test('delete asks for a confirm, then removes the plan', async () => {
    const fake = await openPlans();
    inRow('a1b2c3d4e5f6', 'plan-delete').click();
    await settle();
    expect(fake.calls.filter((c) => c.route === 'plan-delete')).toHaveLength(0);
    inRow('a1b2c3d4e5f6', 'plan-delete-confirm').click();
    await settle();
    expect(fake.calls.filter((c) => c.route === 'plan-delete').map((c) => [c.method, c.pid])).toEqual([['DELETE', 'a1b2c3d4e5f6']]);
    expect(all('plan').map((r) => r.dataset.id)).toEqual(['b2c3d4e5f6a1']);
  });

  test('a 4xx on an action shows its message in the page', async () => {
    const message = 'assistant `cto` has no plan `a1b2c3d4e5f6`';
    await openPlans({ 'plan-pause': () => [404, { error: message, instance: 'cto' }] });
    inRow('a1b2c3d4e5f6', 'plan-pause').click();
    await settle();
    expect(lines('plan-action-error')).toEqual([message]);
  });
});

// #12800: a plan with a check in the shape `ta plan list --json` prints.
describe('routine check', () => {
  const checkPlan = (extra = {}, state = {}) => ({
    id: 'c1',
    title: 'New post',
    instruction: 'Tell me what needs me',
    rule: { kind: 'every', secs: 900 },
    cadence: 'every 15m',
    tz: 'UTC',
    state: 'active',
    next_run_local: '2027-01-05T08:15:00+00:00',
    check: { source: 'email', account: 'work', selection: ['INBOX'] },
    check_state: { last_checked_at: '2027-01-05T08:00:00Z', last_result: 'nothing_new', new_items: 0, left_out: 0, last_error: null, ...state },
    ...extra,
  });
  const edits = (fake) => fake.calls.filter((c) => c.route === 'plan-edit');

  test('shows where it looks and how the last look ended', async () => {
    const old = { last_error: 'no answer in 30 s' };
    const plans = [
      checkPlan({ id: 'c1' }, { ...old, left_out: 2 }),
      checkPlan({ id: 'c2' }, { ...old, last_result: 'reported', new_items: 3 }),
      checkPlan({ id: 'c3' }, { ...old, last_result: 'failed' }),
      checkPlan({ id: 'c4' }, { last_result: 'failed', last_error: 'plan deleted or paused after its claim; not posted' }),
      checkPlan({ id: 'c5' }, { last_checked_at: null, last_result: null }),
    ];
    await openPlans({ plans: () => [200, { plans }] });
    expect(texts('plan-check')[0]).toBe('Looks for new email in account work, label INBOX');
    expect(texts('plan-check-last')).toEqual([
      'Last check 2027-01-05 08:00: nothing new; 2 from lists or promotions left out',
      'Last check 2027-01-05 08:00: 3 new',
      'Last check 2027-01-05 08:00 failed: no answer in 30 s',
      'Last check 2027-01-05 08:00: stopped',
      'Not checked yet',
    ]);
    expect(all('plan-check-last').map((el) => el.classList.contains('failed'))).toEqual([false, false, true, false, false]);
    expect(inRow('c1', 'plan-pause')).not.toBeNull();
    expect(inRow('c1', 'plan-delete')).not.toBeNull();
  });

  test('Edit sends only what changed, never the account, and an ordinary plan has no Edit', async () => {
    const fake = fakeConsole();
    fake.plans.cto.push(checkPlan());
    app = mount(App, { target, props: { api: createApi(fake.fetchImpl) } });
    await settle();
    q('view-plans').click();
    await settle();
    expect(all('plan-edit')).toHaveLength(1);
    inRow('c1', 'plan-edit').click();
    flushSync();
    expect(q('plan-edit-form').textContent).toContain('Account work. It cannot be changed');
    expect(q('plan-edit-save').disabled).toBe(true);
    set('plan-edit-every', 30);
    q('plan-edit-form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await settle();
    expect(edits(fake).map((c) => [c.pid, c.body])).toEqual([['c1', { rule: { kind: 'every', secs: 1800 } }]]);
    expect(inRow('c1', 'plan-cadence').textContent).toBe('every 30m');
    inRow('c1', 'plan-edit').click();
    flushSync();
    set('plan-edit-labels', 'News, INBOX');
    q('plan-edit-form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await settle();
    expect(edits(fake)[1].body).toEqual({ selection: ['News', 'INBOX'] });
  });

  test('a refused edit shows the reason and keeps the plan', async () => {
    const reason = 'a check runs every 5 minutes at most; give a longer interval';
    await openPlans({ plans: () => [200, { plans: [checkPlan()] }], 'plan-edit': () => [400, { error: reason, kind: 'refused' }] });
    q('plan-edit').click();
    flushSync();
    set('plan-edit-every', 1);
    q('plan-edit-form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await settle();
    expect(lines('plan-action-error')[0]).toContain(reason);
    expect(inRow('c1', 'plan-cadence').textContent).toBe('every 15m');
    expect(q('plan-edit-every').value).toBe('1');
  });
});
