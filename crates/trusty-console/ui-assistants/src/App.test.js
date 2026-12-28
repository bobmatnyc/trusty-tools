import { afterEach, beforeEach, describe, expect, test } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import App from './App.svelte';
import { BUSY_TEXT, createApi } from './lib/api.js';
import { dayLabel, timeOfDay, toDate } from './lib/day.js';
import { DAILY_BLOCK, fakeConsole, scheduleAnswer, turnsBody } from './lib/fake.js';
import { MULTI_DAY, NOT_UNDERSTOOD, parseSchedule, zoneRefused } from './lib/scheduleBlock.js';
import ScheduleCard from './ScheduleCard.svelte';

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

/** Let every pending fetch resolve and Svelte flush. */
async function settle() {
  for (let i = 0; i < 10; i += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    flushSync();
  }
}

const q = (id) => target.querySelector(`[data-testid="${id}"]`);
const all = (id) => [...target.querySelectorAll(`[data-testid="${id}"]`)];
const texts = (id) => all(id).map((el) => el.textContent.trim());
const instance = (id) => target.querySelector(`[data-testid="instance"][data-id="${id}"]`);

/** Mount the page over a fake console and let the first load settle. */
async function open(overrides) {
  const fake = fakeConsole(overrides);
  app = mount(App, { target, props: { api: createApi(fake.fetchImpl) } });
  await settle();
  return fake;
}

function type(value) {
  const el = q('question');
  el.value = value;
  el.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
}

function submit() {
  q('ask-form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  flushSync();
}

describe('instance list', () => {
  test('lists the instances and opens the first one, oldest turn first', async () => {
    await open();
    expect(all('instance').map((b) => b.dataset.id)).toEqual(['cto', 'izzie']);
    expect(instance('cto').getAttribute('aria-current')).toBe('true');
    instance('izzie').click();
    await settle();
    expect(texts('turn-question')).toEqual(['first question', 'second question']);
    expect(texts('turn-answer')).toEqual(['first answer', 'second answer']);
  });

  test('an empty list says "no assistant instances" and asks for no history', async () => {
    const fake = await open({ list: () => [200, { instances: [] }] });
    expect(q('no-instances').textContent.trim()).toBe('no assistant instances');
    expect(fake.calls.filter((c) => c.route === 'turns')).toHaveLength(0);
    expect(q('ask-form')).toBeNull();
  });
});

describe('history notes', () => {
  test('a skipped count and a truncated read are both shown', async () => {
    await open({ turns: ({ id }) => [200, turnsBody(id, { skipped: 3, truncated: true })] });
    expect(q('skipped-note').textContent).toContain('3 lines of the history could not be read');
    expect(q('truncated-note').textContent).toContain('showing the newest part of the history');
  });

  test('a clean read shows neither note', async () => {
    await open();
    expect(q('skipped-note')).toBeNull();
    expect(q('truncated-note')).toBeNull();
  });

  test("a late answer for an instance no longer selected is dropped", async () => {
    const fake = await open();
    const releaseIzzie = fake.hold('turns');
    const releaseCto = fake.hold('turns');
    instance('izzie').click();
    await settle();
    instance('cto').click();
    await settle();
    releaseCto();
    await settle();
    releaseIzzie();
    await settle();
    expect(texts('turn-question')).toEqual(['cto question']);
  });
});

describe('ask', () => {
  test('submit is disabled and pending while an ask runs; a 200 appends the turn', async () => {
    const fake = await open();
    instance('izzie').click();
    await settle();
    expect(q('ask').disabled).toBe(true);
    type('what is on fire');
    expect(q('ask').disabled).toBe(false);
    const release = fake.hold('ask');
    submit();
    await settle();
    expect(q('ask').disabled).toBe(true);
    expect(q('ask').textContent.trim()).toBe('Asking…');
    expect(q('ask-pending').textContent).toContain('asking izzie');
    submit();
    await settle();
    expect(fake.calls.filter((c) => c.route === 'ask')).toHaveLength(1);
    release();
    await settle();
    expect(texts('turn-question')).toEqual(['first question', 'second question', 'what is on fire']);
    expect(texts('turn-answer').at(-1)).toBe('answer to what is on fire');
    expect(q('question').value).toBe('');
    expect(q('ask').textContent.trim()).toBe('Ask');
  });

  test('an answer with no history loaded is shown in a notice, not lost', async () => {
    await open({ turns: () => [500, { error: 'cannot read the turn log' }] });
    expect(q('history-error')).not.toBeNull();
    type('still there?');
    submit();
    await settle();
    expect(q('ask-answer').textContent).toContain('answer to still there?');
    expect(q('ask-answer').textContent).toContain('still there?');
  });

  test('a reselection mid-ask reloads the history instead of appending a duplicate', async () => {
    let logged = false;
    const fake = await open({
      turns: ({ id }) => {
        const extra = id === 'cto' && logged ? [{ at: 't', question: 'mid', answer: 'answer to mid' }] : [];
        return [200, turnsBody(id, { turns: [...turnsBody(id).turns, ...extra] })];
      },
    });
    type('mid');
    const release = fake.hold('ask');
    submit();
    await settle();
    // The daemon has logged the turn; its reply is still on the way.
    logged = true;
    instance('izzie').click();
    await settle();
    instance('cto').click();
    await settle();
    release();
    await settle();
    expect(texts('turn-question')).toEqual(['cto question', 'mid']);
  });

  test('model output renders as text, never as HTML', async () => {
    const evil = '<img src=x onerror="window.__pwned=1"><b>bold</b>';
    await open({ ask: () => [200, { instance: 'cto', answer: evil }] });
    type('hi');
    submit();
    await settle();
    expect(texts('turn-answer').at(-1)).toBe(evil);
    expect(target.querySelector('img')).toBeNull();
    expect(target.querySelector('b')).toBeNull();
  });

  const hint = 'run `ta ask-daemon cto` in a terminal and leave it running; the console never starts an assistant';
  const failures = [
    ['503 shows the hint verbatim', 503, { error: 'assistant not running', instance: 'cto', hint }, hint],
    ['429 says busy', 429, { error: 'assistants busy', kind: 'busy' }, BUSY_TEXT],
    ['504 shows the error and kind', 504, { error: 'the assistant did not answer in time', kind: 'timeout' }, 'the assistant did not answer in time (timeout)'],
    ['502 shows the error and kind', 502, { error: 'the assistant could not answer', kind: 'ask' }, 'the assistant could not answer (ask)'],
    ['413 shows the error', 413, { error: 'a question is at most 16384 bytes' }, 'a question is at most 16384 bytes'],
    ['400 shows the error', 400, { error: 'the question may not be blank' }, 'the question may not be blank'],
  ];
  test.each(failures)('%s', async (_name, status, body, line) => {
    await open({ ask: () => [status, body] });
    type('hi');
    submit();
    await settle();
    const shown = [...q('ask-error').querySelectorAll('p')].map((p) => p.textContent);
    expect(shown).toContain(line);
    // The failed turn is not appended, and the question stays for a retry.
    expect(texts('turn-question')).toEqual(['cto question']);
    expect(q('question').value).toBe('hi');
    expect(q('ask').disabled).toBe(false);
  });
});

// #13112: the history is drawn from the stored turns alone, so a reload shows the same separators.
describe('day separators', () => {
  const kinds = () => [...target.querySelectorAll('[data-testid="day-sep"], [data-testid="turn"]')].map((el) =>
    el.dataset.testid === 'day-sep' ? 'sep:' + el.textContent.trim() : 'turn:' + el.querySelector('[data-testid="turn-question"]').textContent);

  test('a stored history opens each local day with a separator and shows a local time per turn', async () => {
    const now = new Date();
    const stored = [
      { at: '2026-11-20T10:00:00Z', question: 'old', answer: 'a' },
      { at: now.toISOString(), question: 'new one', answer: 'b' },
      { at: now.toISOString(), question: 'new two', answer: 'c' },
    ];
    const first = toDate(stored[0].at);
    for (let load = 0; load < 2; load += 1) {
      if (app) unmount(app);
      await open({ turns: ({ id }) => [200, turnsBody(id, { turns: stored })] });
      expect(kinds()).toEqual(['sep:' + dayLabel(first), 'turn:old', 'sep:Today', 'turn:new one', 'turn:new two']);
      expect(texts('turn-time')).toEqual([timeOfDay(first), timeOfDay(now), timeOfDay(now)]);
      expect(q('turn-time').getAttribute('datetime')).toBe('2026-11-20T10:00:00Z');
    }
  });

  // #13112 slice 1b: the row shows when the ask was received; the answer time is labelled.
  test('a turn with asked_at shows the ask time and labels the answer time', async () => {
    const turn = { asked_at: '2026-11-20T09:59:00Z', at: '2026-11-20T10:01:00Z', question: 'q', answer: 'a' };
    const old = { at: '2026-11-20T10:05:00Z', question: 'o', answer: 'b' };
    await open({ turns: ({ id }) => [200, turnsBody(id, { turns: [turn, old] })] });
    const asked = toDate(turn.asked_at);
    expect(texts('turn-time')).toEqual([timeOfDay(asked), timeOfDay(toDate(old.at))]);
    const [first, second] = target.querySelectorAll('[data-testid="turn-time"]');
    expect(first.getAttribute('datetime')).toBe(turn.asked_at);
    expect(first.getAttribute('title')).toBe('asked 2026-11-20T09:59:00Z, answered 2026-11-20T10:01:00Z');
    expect(second.getAttribute('datetime')).toBe(old.at);
    expect(second.getAttribute('title')).toBe(old.at);
  });

  // #13112 slice 2: a finished scheduled run is labelled in text; an ordinary turn is not.
  test('a scheduled turn shows "Sent by scheduled task"; an ordinary turn does not', async () => {
    const scheduled = { at: '2026-11-20T10:00:00Z', question: 'daily brief', answer: 'done', origin: 'scheduled' };
    const ordinary = { at: '2026-11-20T10:05:00Z', question: 'q', answer: 'a' };
    await open({ turns: ({ id }) => [200, turnsBody(id, { turns: [scheduled, ordinary] })] });
    const rows = all('turn');
    expect(rows).toHaveLength(2);
    const label = rows[0].querySelector('[data-testid="turn-origin"]');
    expect(label?.textContent.trim()).toBe('Sent by scheduled task');
    expect(rows[1].querySelector('[data-testid="turn-origin"]')).toBeNull();
  });

  // #14492: an answer of the Architect is not the assistant's answer to a question of the owner.
  test('an answer of the Architect is labelled, shows no question and gives no card', async () => {
    const reply = { at: '2026-11-20T10:00:00Z', question: 'Message arch-1 to the Architect', answer: scheduleAnswer(DAILY_BLOCK, '**Merge** it.'), origin: 'architect', thread_key: 'thr_a' };
    const ordinary = { at: '2026-11-20T10:05:00Z', question: 'q', answer: 'a' };
    await open({ turns: ({ id }) => [200, turnsBody(id, { turns: [reply, ordinary] })] });
    expect(texts('turn-origin')).toEqual(['Answer from the Architect']);
    expect(texts('turn-question')).toEqual(['q']);
    expect(texts('turn-answer')).toEqual(['**Merge** it.', 'a']);
    expect(all('schedule-card')).toHaveLength(0);
  });

  // #12800: a check's result names the check; a failure reads as one; neither ever proposes a plan.
  test('a routine check shows its name and result, a failed one says so, and neither gives a card', async () => {
    const run = (failed, answer) => ({ at: '2026-11-20T10:00:00Z', question: 'Routine check "New post"', answer, origin: 'scheduled', plan: 'c1', check: { title: 'New post', failed } });
    const turns = [run(false, scheduleAnswer(DAILY_BLOCK, '2 new messages')), run(true, 'This check failed: no answer in 30 s.')];
    const fake = await open({ turns: ({ id }) => [200, turnsBody(id, { turns })] });
    expect(texts('turn-check')).toEqual(['Routine check · New post', 'Routine check failed · New post']);
    expect(all('turn-check').map((el) => el.classList.contains('failed'))).toEqual([false, true]);
    expect(texts('turn-answer')).toEqual(['2 new messages', 'This check failed: no answer in 30 s.']);
    expect(all('turn-question')).toHaveLength(0);
    expect(all('turn-origin')).toHaveLength(0);
    expect(all('schedule-card')).toHaveLength(0);
    expect(fake.calls.filter((c) => c.route.startsWith('plan'))).toHaveLength(0);
  });

  test('an answered ask joins today\'s group without a second separator', async () => {
    await open({ turns: ({ id }) => [200, turnsBody(id, { turns: [{ at: new Date().toISOString(), question: 'q', answer: 'a' }] })] });
    type('later');
    submit();
    await settle();
    expect(kinds()).toEqual(['sep:Today', 'turn:q', 'turn:later']);
  });
});

// See #13112 slice 4: a ```schedule block in an owner answer becomes a confirm card.
describe('schedule card', () => {
  const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const block = scheduleAnswer(DAILY_BLOCK);
  const turnWith = (extra) => ({ at: '2026-11-20T10:00:00Z', question: 'q', answer: block, ...extra });
  const cardIn = (row) => row.querySelector('[data-testid="schedule-card"]');
  const creates = (fake) => fake.calls.filter((c) => c.route === 'plan-create');

  // The one exclusion proof: the same valid block on a plan turn gives no card and no create.
  test('the same block on a scheduled or plan-thread turn gives no card and no createPlan; an owner turn does', async () => {
    const turns = [
      turnWith({ origin: 'scheduled' }),
      turnWith({ thread_key: 'plan_morning_mail' }),
      turnWith({ origin: 'mystery' }),
      turnWith({ question: 'owner asks' }),
    ];
    const fake = await open({ turns: ({ id }) => [200, turnsBody(id, { turns })] });
    const rows = all('turn');
    expect(rows).toHaveLength(4);
    expect(rows.map((r) => cardIn(r) !== null)).toEqual([false, false, false, true]);
    expect(all('schedule-note')).toHaveLength(0);
    all('schedule-create').forEach((b) => b.click());
    await settle();
    expect(creates(fake)).toHaveLength(1);
    expect(creates(fake)[0].body.instruction).toBe(DAILY_BLOCK.instruction);
  });

  // See #13112 crit 4: tool output never creates a task. A turn line holds only the question and
  // the final answer (console `assistants_uds/turns.rs` `TurnRecord`, deny_unknown_fields); the one
  // tool-call output the page receives is the ask 200's `files` (`ask_route.rs`: the names the ask's
  // save calls returned). A valid block there, with none in the answer, gives no card and no POST.
  test('a block in the ask reply\'s tool-call files, not in its answer, gives no card and no createPlan', async () => {
    const fake = await open({ ask: ({ id }) => [200, { instance: id, answer: 'Saved the note.', files: [block] }] });
    type('save my note');
    submit();
    await settle();
    expect(texts('turn-answer').at(-1)).toBe('Saved the note.');
    expect(all('schedule-card')).toHaveLength(0);
    expect(all('schedule-note')).toHaveLength(0);
    expect(creates(fake)).toHaveLength(0);
  });

  test('an asked answer shows the card; Create posts only the plan fields with the browser zone', async () => {
    const fake = await open({ ask: ({ id }) => [200, { instance: id, answer: scheduleAnswer(DAILY_BLOCK) }] });
    type('every morning at 8, summarize my unread email');
    submit();
    await settle();
    expect(q('schedule-instruction').textContent).toBe('Summarize my unread email');
    expect(q('schedule-when').textContent).toBe('Every day at 08:00');
    expect(q('schedule-zone').textContent).toBe(`Times are in ${zone}`);
    expect(q('schedule-drafts').textContent).toBe('Drafts only, never sends');
    expect(creates(fake)).toHaveLength(0);
    q('schedule-create').click();
    await settle();
    expect(creates(fake)).toHaveLength(1);
    expect(creates(fake)[0].body).toEqual({ instruction: DAILY_BLOCK.instruction, rule: DAILY_BLOCK.rule, title: 'Morning mail', tz: zone });
    expect(q('schedule-created').textContent).toBe('Scheduled task created: new1');
    expect(q('schedule-create')).toBeNull();
  });

  // See #14325: the card and Create use the zone the owner named. The London dates are the days around its
  // 2027-03-28 clock change: the zone's name is posted, never an offset, so 16:00 is 16:00 in London on both.
  test.each([
    ['UTC', { kind: 'weekly', weekday: 'fri', at: '16:00' }, 'Every Friday at 16:00'],
    ['Europe/London', { kind: 'once', at: '2027-03-27T16:00' }, 'Once, on 2027-03-27 at 16:00'],
    ['Europe/London', { kind: 'once', at: '2027-03-29T16:00' }, 'Once, on 2027-03-29 at 16:00'],
  ])('a block naming %s shows and posts that zone (%o)', async (tz, rule, when) => {
    const named = scheduleAnswer({ instruction: 'Check the build', rule, tz });
    const fake = await open({ turns: ({ id }) => [200, turnsBody(id, { turns: [turnWith({ answer: named })] })] });
    expect(q('schedule-when')?.textContent).toBe(when);
    expect(q('schedule-zone').textContent).toBe(`Times are in ${tz}`);
    q('schedule-create').click();
    await settle();
    expect(creates(fake).map((c) => c.body)).toEqual([{ instruction: 'Check the build', rule, tz }]);
  });

  // See #14325: a 16:00 UTC plan exists and the owner says "make that 16:00 my time".
  describe('an equal plan held in some zone, on a card in America/New_York', () => {
    const asked = { instruction: 'Check the build', rule: { kind: 'weekly', weekday: 'fri', at: '16:00' } };
    const openCard = async (tz, extra = {}) => {
      const fake = fakeConsole({ plans: () => [200, { plans: [{ id: 'p1', state: 'active', ...asked, tz }] }] });
      const schedule = parseSchedule(scheduleAnswer({ ...asked, ...extra }));
      app = mount(ScheduleCard, { target, props: { api: createApi(fake.fetchImpl), instance: 'cto', schedule, zone: 'America/New_York' } });
      await settle();
      return fake;
    };

    test('UTC: the card names the plan and its zone, and Create posts the zone shown', async () => {
      const fake = await openCard('UTC');
      expect(q('schedule-zone').textContent).toBe('Times are in America/New_York');
      expect(q('schedule-exists')).toBeNull();
      expect(q('schedule-elsewhere')?.textContent).toBe('Already scheduled in UTC (plan p1)');
      q('schedule-create').click();
      await settle();
      expect(creates(fake).map((c) => c.body)).toEqual([{ ...asked, tz: 'America/New_York' }]);
    });

    test('another name of the zone shown: already scheduled, no Create', async () => {
      await openCard('US/Eastern');
      expect(q('schedule-exists')?.textContent).toBe('Already scheduled (plan p1)');
      expect(q('schedule-elsewhere')).toBeNull();
      expect(q('schedule-create')).toBeNull();
    });

    test('a block that names its zone offers Create with no such line', async () => {
      await openCard('UTC', { tz: 'America/New_York' });
      expect(q('schedule-elsewhere')).toBeNull();
      expect(q('schedule-create').disabled).toBe(false);
    });

    test('markup in the zone is drawn as text', async () => {
      await openCard('<img src=x>');
      expect(q('schedule-elsewhere')?.textContent).toBe('Already scheduled in <img src=x> (plan p1)');
      expect(target.querySelector('img')).toBeNull();
    });
  });

  test('a block naming an unknown zone shows why, no card and no Create', async () => {
    const named = scheduleAnswer({ ...DAILY_BLOCK, tz: 'Mars/Base' });
    const fake = await open({ turns: ({ id }) => [200, turnsBody(id, { turns: [turnWith({ answer: named })] })] });
    expect(texts('schedule-note')).toEqual([zoneRefused('Mars/Base')]);
    expect(q('schedule-card')).toBeNull();
    expect(q('schedule-create')).toBeNull();
    expect(creates(fake)).toHaveLength(0);
  });

  test('an instruction with no messages shows no drafts note', async () => {
    const quiet = { instruction: 'Check the build', rule: { kind: 'hourly' } };
    await open({ turns: ({ id }) => [200, turnsBody(id, { turns: [turnWith({ answer: scheduleAnswer(quiet) })] })] });
    expect(q('schedule-card')).not.toBeNull();
    expect(q('schedule-drafts')).toBeNull();
  });

  test('a 400 shows the CLI message inline and Create stays', async () => {
    const fake = await open({
      turns: ({ id }) => [200, turnsBody(id, { turns: [turnWith()] })],
      'plan-create': () => [400, { error: 'unknown time zone `Mars/Base`' }],
    });
    q('schedule-create').click();
    await settle();
    expect(creates(fake)).toHaveLength(1);
    expect(q('schedule-error').textContent).toContain('unknown time zone `Mars/Base`');
    expect(q('schedule-create')).not.toBeNull();
    expect(q('schedule-created')).toBeNull();
  });

  // See #13112 fix round: a card shown again after a reload never makes the same plan twice.
  test('after a reload the same block shows "Already scheduled" and makes no second POST', async () => {
    const fake = await open({ turns: ({ id }) => [200, turnsBody(id, { turns: [turnWith()] })] });
    q('schedule-create').click();
    await settle();
    expect(q('schedule-created').textContent).toBe('Scheduled task created: new1');
    instance('cto').click();
    await settle();
    expect(q('schedule-card')).not.toBeNull();
    expect(q('schedule-exists')?.textContent).toBe('Already scheduled (plan new1)');
    expect(q('schedule-create')).toBeNull();
    expect(creates(fake)).toHaveLength(1);
  });

  // See #13112: a plan that already ran, or is paused, still holds the block; no Create.
  test('a complete or paused plan with the same block shows its status and no Create', async () => {
    const held = (state, extra) => ({ id: 'done1', state, instruction: DAILY_BLOCK.instruction, rule: DAILY_BLOCK.rule, tz: 'UTC', ...extra });
    for (const [plan, want] of [
      [held('complete', { last_slot: '2027-01-05T08:00:00Z' }), 'Ran on 2027-01-05 08:00 (plan done1)'],
      [held('paused'), 'Already scheduled, paused (plan done1)'],
    ]) {
      const fake = await open({
        turns: ({ id }) => [200, turnsBody(id, { turns: [turnWith({ answer: scheduleAnswer({ ...DAILY_BLOCK, tz: 'UTC' }) })] })],
        plans: () => [200, { plans: [plan] }],
      });
      expect(q('schedule-exists')?.textContent).toBe(want);
      expect(q('schedule-create')).toBeNull();
      expect(creates(fake)).toHaveLength(0);
      unmount(app);
      app = null;
      target.replaceChildren();
    }
  });

  test('Create is off while the plan list is read, while the POST runs, and when the list fails', async () => {
    const fake = fakeConsole({ turns: ({ id }) => [200, turnsBody(id, { turns: [turnWith()] })] });
    const releaseList = fake.hold('plans');
    app = mount(App, { target, props: { api: createApi(fake.fetchImpl) } });
    await settle();
    expect(q('schedule-create').disabled).toBe(true);
    releaseList();
    await settle();
    expect(q('schedule-create').disabled).toBe(false);
    const releaseCreate = fake.hold('plan-create');
    q('schedule-create').click();
    await settle();
    expect(q('schedule-create').disabled).toBe(true);
    q('schedule-create').click();
    releaseCreate();
    await settle();
    expect(creates(fake)).toHaveLength(1);
    unmount(app);
    app = null;
    const down = await open({
      turns: ({ id }) => [200, turnsBody(id, { turns: [turnWith()] })],
      plans: () => [503, { error: 'the ta binary was not found', hint: 'install ta' }],
    });
    expect(q('schedule-check-error').textContent).toContain('the ta binary was not found');
    expect(q('schedule-create').disabled).toBe(true);
    expect(creates(down)).toHaveLength(0);
  });

  // #12800: the card names the account, labels, interval and instruction; the store's refusal is shown as it is.
  test('a proposed check shows what it does and is created only by the click', async () => {
    const check = { source: 'email', account: 'work', selection: ['INBOX', 'News'] };
    const block = { instruction: 'Tell me what needs me', rule: { kind: 'every', secs: 900 }, check };
    const turns = ({ id }) => [200, turnsBody(id, { turns: [{ at: '2026-11-20T10:00:00Z', question: 'q', answer: scheduleAnswer(block), origin: 'owner' }] })];
    const reason = 'a check runs every 5 minutes at most; give a longer interval';
    const fake = await open({ turns, 'plan-create': () => [400, { error: reason, kind: 'refused' }] });
    expect(q('schedule-instruction').textContent).toBe('Tell me what needs me');
    expect(q('schedule-when').textContent).toBe('Every 15 minutes');
    expect(q('schedule-check').textContent).toBe('Looks for new email in account work, labels INBOX, News');
    expect(q('schedule-check-only').textContent).toContain('It has no tools');
    expect(creates(fake)).toHaveLength(0);
    q('schedule-create').click();
    await settle();
    expect(creates(fake)).toHaveLength(1);
    expect(creates(fake)[0].body).toMatchObject({ rule: block.rule, check });
    expect(q('schedule-error').textContent).toContain(reason);
  });

  test('Dismiss hides the card and creates nothing', async () => {
    const fake = await open({ turns: ({ id }) => [200, turnsBody(id, { turns: [turnWith()] })] });
    q('schedule-dismiss').click();
    flushSync();
    expect(q('schedule-card')).toBeNull();
    expect(creates(fake)).toHaveLength(0);
  });

  // See #13175: the card stands for the block; the answer text never shows the fence or its JSON.
  const noFence = (text) => !text.includes('```') && !text.includes('"rule"') && !text.includes('"instruction"');

  test('a saved owner turn shows the answer without the fence and still shows the card', async () => {
    await open({ turns: ({ id }) => [200, turnsBody(id, { turns: [turnWith()] })] });
    expect(q('turn-answer').textContent).toBe('I can set that up. Confirm it below.');
    expect(q('schedule-card')).not.toBeNull();
  });

  test('an asked answer hides the fence and shows the card', async () => {
    await open({ ask: ({ id }) => [200, { instance: id, answer: block }] });
    type('every morning at 8, summarize my unread email');
    submit();
    await settle();
    expect(texts('turn-answer').at(-1)).toBe('I can set that up. Confirm it below.');
    expect(all('schedule-card')).toHaveLength(1);
  });

  test('an asked answer shown in the notice, with no history loaded, hides the fence and shows the card', async () => {
    await open({ turns: () => [500, { error: 'cannot read the turn log' }], ask: ({ id }) => [200, { instance: id, answer: block }] });
    type('every morning at 8, summarize my unread email');
    submit();
    await settle();
    expect(q('ask-answer-text').textContent).toBe('I can set that up. Confirm it below.');
    expect(q('schedule-card')).not.toBeNull();
  });

  test('an invalid or partial block shows no raw JSON, a note and no card', async () => {
    const broken = scheduleAnswer('{"instruction": "x", "rule": ');
    const partial = 'Working on it.\n\n```schedule\n{"instruction": "Check the build", "rule": {"kind": "hourly"}}';
    const task = turnWith({ origin: 'scheduled' });
    await open({ turns: ({ id }) => [200, turnsBody(id, { turns: [turnWith({ answer: broken }), turnWith({ answer: partial }), task] })] });
    expect(texts('turn-answer')).toEqual(['I can set that up. Confirm it below.', 'Working on it.', 'I can set that up. Confirm it below.']);
    expect(all('turn-answer').every((el) => noFence(el.textContent))).toBe(true);
    expect(q('schedule-card')).toBeNull();
    expect(texts('schedule-note')).toEqual([NOT_UNDERSTOOD, NOT_UNDERSTOOD]);
  });

  test('a block-only answer shows an empty answer, as an empty answer does, and the card', async () => {
    const only = scheduleAnswer(DAILY_BLOCK, '').replace(/^\n+/, '');
    await open({ turns: ({ id }) => [200, turnsBody(id, { turns: [turnWith({ answer: only }), turnWith({ answer: '' })] })] });
    expect(all('turn-answer').map((el) => el.textContent)).toEqual(['', '']);
    expect(all('schedule-card')).toHaveLength(1);
  });

  test('a multi-day request and a broken block show a note and no card', async () => {
    const multi = scheduleAnswer({ instruction: 'Check mail every weekday', rule: { kind: 'daily', at: '08:00' } });
    const broken = scheduleAnswer('{"instruction": "x", "rule": ');
    await open({ turns: ({ id }) => [200, turnsBody(id, { turns: [turnWith({ answer: multi }), turnWith({ answer: broken })] })] });
    expect(q('schedule-card')).toBeNull();
    expect(texts('schedule-note')).toEqual([MULTI_DAY, NOT_UNDERSTOOD]);
  });
});
