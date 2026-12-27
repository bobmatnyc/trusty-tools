// See #13112 slice 4: the ```schedule block parser, validator and exclusion.
import { describe, expect, test } from 'vitest';
import { scheduleAnswer } from './fake.js';
import {
  MULTI_DAY,
  NOT_UNDERSTOOD,
  describeRule,
  findElsewhere,
  findScheduled,
  mentionsMessages,
  parseSchedule,
  scheduleAllowed,
  scheduledStatus,
  stripSchedule,
  zoneRefused,
} from './scheduleBlock.js';

const block = (rule, extra = {}) => scheduleAnswer({ instruction: 'Check the build', rule, ...extra });

describe('parseSchedule', () => {
  test('an answer with no schedule fence is null', () => {
    expect(parseSchedule('Plain answer.\n\n```js\n{"rule": 1}\n```')).toBeNull();
    expect(parseSchedule(undefined)).toBeNull();
  });

  test.each([
    [{ kind: 'once', at: '2027-01-05T09:30' }],
    [{ kind: 'every', secs: 900 }],
    [{ kind: 'hourly' }],
    [{ kind: 'daily', at: '08:00' }],
    [{ kind: 'weekly', weekday: 'fri', at: '17:00' }],
    [{ kind: 'weekly', weekday: 'Friday', at: '17:00' }],
    [{ kind: 'monthly', day: 1, at: '09:00' }],
  ])('a valid %o rule gives the route-shaped plan', (rule) => {
    expect(parseSchedule(block(rule, { title: ' Build ' }))).toEqual({
      ok: true,
      plan: { instruction: 'Check the build', rule, title: 'Build' },
    });
  });

  test.each([
    ['not JSON', scheduleAnswer('{instruction: nope')],
    ['an array', scheduleAnswer('[]')],
    ['a blank tz', block({ kind: 'daily', at: '08:00' }, { tz: ' ' })],
    ['a null tz', block({ kind: 'daily', at: '08:00' }, { tz: null })],
    ['a zone inside the rule', block({ kind: 'daily', at: '08:00', tz: 'UTC' })],
    ['a blank instruction', scheduleAnswer({ instruction: '  ', rule: { kind: 'hourly' } })],
    ['an unknown kind', block({ kind: 'yearly', at: '08:00' })],
    ['an extra rule key', block({ kind: 'hourly', at: '08:00' })],
    ['a missing at', block({ kind: 'daily' })],
    ['a bad time', block({ kind: 'daily', at: '24:00' })],
    ['a bad date', block({ kind: 'once', at: '2027-02-30T09:00' })],
    ['a part minute', block({ kind: 'every', secs: 90 })],
    ['day 32', block({ kind: 'monthly', day: 32, at: '09:00' })],
    ['a bad weekday', block({ kind: 'weekly', weekday: 'someday', at: '09:00' })],
    ['a multi-line title', block({ kind: 'hourly' }, { title: 'a\nb' })],
    ['two blocks', `${block({ kind: 'hourly' })}\n${block({ kind: 'hourly' })}`],
    ['an unclosed fence', '```schedule\n{"instruction": "x", "rule": {"kind": "hourly"}}'],
  ])('%s is not understood', (_, text) => {
    expect(parseSchedule(text)).toEqual({ ok: false, refused: false, reason: NOT_UNDERSTOOD });
  });

  test.each([
    ['a weekday list', block({ kind: 'weekly', weekday: ['mon', 'wed'], at: '09:00' })],
    ['a joined weekday', block({ kind: 'weekly', weekday: 'mon,wed', at: '09:00' })],
    ['every weekday', scheduleAnswer({ instruction: 'Check mail every weekday', rule: { kind: 'daily', at: '08:00' } })],
    ['two named days', scheduleAnswer({ instruction: 'Review on Monday and Thursday', rule: { kind: 'weekly', weekday: 'mon', at: '08:00' } })],
  ])('%s is refused as multi-day', (_, text) => {
    expect(parseSchedule(text)).toEqual({ ok: false, refused: true, reason: MULTI_DAY });
  });
});

// See #14325: a zone the owner named is kept or refused, never replaced.
describe('a named time zone', () => {
  const weekly = { kind: 'weekly', weekday: 'fri', at: '16:00' };

  test.each(['UTC', 'GMT', 'Europe/London', 'America/New_York', 'America/Argentina/Buenos_Aires', 'America/Port-au-Prince'])(
    '%s is on the plan, with the rule unchanged',
    (tz) => {
      expect(parseSchedule(block(weekly, { tz }))).toEqual({ ok: true, plan: { instruction: 'Check the build', rule: weekly, tz } });
    },
  );

  test('the name rule hides no Area/City zone the runtime lists', () => {
    const listed = Intl.supportedValuesOf('timeZone').filter((tz) => tz.includes('/') && !tz.startsWith('Etc/'));
    expect(listed.length).toBeGreaterThan(300);
    expect(listed.filter((tz) => !parseSchedule(block(weekly, { tz })).ok)).toEqual([]);
  });

  test.each(['Mars/Base', '+05:00', 'UTC+5', 'Etc/GMT+5', 'EST', 'utc', 'local'])('%s is refused by name', (tz) => {
    expect(parseSchedule(block(weekly, { tz }))).toEqual({ ok: false, refused: true, reason: zoneRefused(tz) });
    expect(zoneRefused(tz)).toContain(`"${tz}" cannot be used, so no task was proposed`);
  });

  test('a plan in another zone does not hold a block that names one', () => {
    const listed = (id, tz) => ({ id, state: 'active', instruction: 'Check the build', rule: weekly, tz });
    const plans = [listed('ny', 'America/New_York'), listed('utc', 'UTC')];
    const planOf = (extra) => parseSchedule(block(weekly, extra)).plan;
    expect(findScheduled(plans, planOf({ tz: 'UTC' }), 'UTC')?.id).toBe('utc');
    expect(findScheduled(plans, planOf({ tz: 'Europe/London' }), 'Europe/London')).toBeNull();
    expect(findElsewhere(plans, planOf({ tz: 'Europe/London' }), 'Europe/London')).toBeNull();
  });
});

describe('scheduleAllowed', () => {
  test.each([
    [{ answer: 'a' }, true],
    [{ answer: 'a', origin: 'owner' }, true],
    [{ answer: 'a', thread_key: 'tui_1' }, true],
    [{ answer: 'a', origin: 'scheduled' }, false],
    [{ answer: 'a', origin: 'mystery' }, false],
    [{ answer: 'a', origin: null }, false],
    [{ answer: 'a', thread_key: 'plan_a1b2' }, false],
    [{ answer: 'a', thread_key: 7 }, false],
    [null, false],
  ])('%o -> %s', (turn, want) => {
    expect(scheduleAllowed(turn)).toBe(want);
  });
});

describe('describeRule and mentionsMessages', () => {
  test.each([
    [{ kind: 'once', at: '2027-01-05T09:30' }, 'Once, on 2027-01-05 at 09:30'],
    [{ kind: 'every', secs: 900 }, 'Every 15 minutes'],
    [{ kind: 'every', secs: 7200 }, 'Every 2 hours'],
    [{ kind: 'hourly' }, 'Every hour, on the hour'],
    [{ kind: 'daily', at: '08:00' }, 'Every day at 08:00'],
    [{ kind: 'weekly', weekday: 'fri', at: '17:00' }, 'Every Friday at 17:00'],
    [{ kind: 'monthly', day: 22, at: '09:00' }, 'On the 22nd of every month at 09:00'],
  ])('%o reads %s', (rule, words) => {
    expect(describeRule(rule)).toBe(words);
  });

  test.each([
    ['Email Sam the weekly numbers', true],
    ['Send the report to the team', true],
    ['Post a Slack update', true],
    ['Text Alex a reminder', true],
    ['Reply to the vendor thread', true],
    ['Forward the invoice to accounting', true],
    ['Notify the team when the build breaks', true],
    ['DM Sam the agenda', true],
    ['Post the summary in the channel', true],
    ['WhatsApp Mom the flight time', true],
    ['SMS me the score', true],
    ['Check the build', false],
    ['Postpone nothing; review the repository', false],
    // See #13112: a reply to someone is a message; an answer format is not.
    ['Reply to Sam with the totals', true],
    ['Replying to the vendor, attach the invoice', true],
    ['Post the numbers to #general', true],
    ['Check the build and reply with the word OK', false],
    ['Reply only with the number of open tickets', false],
    ['Answer with one line; replies stay short', false],
    ['Post-mortem review of the outage', false],
  ])('%s -> %s', (instruction, want) => {
    expect(mentionsMessages(instruction)).toBe(want);
  });
});

describe('findScheduled', () => {
  const plan = { instruction: 'Check the build', rule: { kind: 'weekly', weekday: 'Friday', at: '17:00' } };
  const listed = (extra) => ({ id: 'p1', state: 'active', instruction: 'Check the build', rule: { kind: 'weekly', weekday: 'fri', at: '17:00' }, tz: 'UTC', ...extra });

  test.each([
    ['an active plan with the same instruction and rule', [listed()], 'p1'],
    // See #13112: any plan that is not deleted holds the block.
    ['a paused one', [listed({ state: 'paused' })], 'p1'],
    ['a complete one', [listed({ state: 'complete' })], 'p1'],
    ['a missed one', [listed({ state: 'missed' })], 'p1'],
    ['a deleted one', [listed({ state: 'deleted' })], null],
    ['one with no state', [listed({ state: undefined })], null],
    ['an active one before a complete one', [listed({ id: 'p0', state: 'complete' }), listed()], 'p1'],
    ['another instruction', [listed({ instruction: 'Check the tests' })], null],
    ['another time', [listed({ rule: { kind: 'weekly', weekday: 'fri', at: '18:00' } })], null],
    ['another kind', [listed({ rule: { kind: 'daily', at: '17:00' } })], null],
    ['no list', undefined, null],
    // See #14325: only a plan in the zone the card shows holds the block; two names of one zone are one zone.
    ['the zone under another name', [listed({ tz: 'Etc/UTC' })], 'p1'],
    ['another zone', [listed({ tz: 'America/New_York' })], null],
    ['no zone recorded', [listed({ tz: undefined })], null],
    ['an unknown zone', [listed({ tz: 'Mars/Base' })], null],
  ])('%s -> %s', (_, plans, want) => {
    expect(findScheduled(plans, plan, 'UTC')?.id ?? null).toBe(want);
  });

  // See #14325: the card names the plan it would otherwise be mistaken for, and that plan's zone.
  test.each([
    ['active in another zone', { tz: 'America/New_York' }, 'Already scheduled in America/New_York (plan p1)'],
    ['paused', { tz: 'America/New_York', state: 'paused' }, 'Already scheduled in America/New_York, paused (plan p1)'],
    ['complete', { tz: 'America/New_York', state: 'complete', last_slot: '2027-01-05T14:00:00Z' }, 'Ran on 2027-01-05 09:00 in America/New_York (plan p1)'],
    ['missed', { tz: 'America/New_York', state: 'missed' }, 'Missed its run time in America/New_York (plan p1)'],
    ['no zone recorded', { tz: undefined }, 'Already scheduled with no time zone recorded (plan p1)'],
    ['the zone shown', {}, null],
    ['the zone shown under another name', { tz: 'Etc/UTC' }, null],
    ['deleted', { tz: 'America/New_York', state: 'deleted' }, null],
  ])('elsewhere: %s', (_, extra, want) => {
    const found = findElsewhere([listed(extra)], plan, 'UTC');
    expect(found && scheduledStatus(found, true)).toBe(want);
  });
});

// See #13112: the card names the existing plan's status instead of offering Create.
describe('scheduledStatus', () => {
  const p = (extra) => ({ id: 'p1', tz: 'America/New_York', last_slot: null, ...extra });
  test.each([
    ['active', p({ state: 'active' }), 'Already scheduled (plan p1)'],
    ['paused', p({ state: 'paused' }), 'Already scheduled, paused (plan p1)'],
    ['complete, in its zone', p({ state: 'complete', last_slot: '2027-01-05T14:00:00Z' }), 'Ran on 2027-01-05 09:00 (plan p1)'],
    ['complete, no slot', p({ state: 'complete' }), 'Already ran (plan p1)'],
    ['complete, bad zone', p({ state: 'complete', tz: 'Mars/Base', last_slot: '2027-01-05T14:00:00Z' }), 'Ran on 2027-01-05 14:00 UTC (plan p1)'],
    ['missed', p({ state: 'missed' }), 'Missed its run time (plan p1)'],
    ['another state', p({ state: 'parked' }), 'Already exists, parked (plan p1)'],
  ])('%s', (_, found, want) => {
    expect(scheduledStatus(found)).toBe(want);
  });
});

// See #13112 fix round: the same input ta-chat's parity test sends to its inline parser.
test('a non-string time is not understood', () => {
  expect(parseSchedule(block({ kind: 'daily', at: ['08:00'] }))).toEqual({ ok: false, refused: false, reason: NOT_UNDERSTOOD });
});

// See #13175: the printed answer drops every ```schedule fence; the card stands for it.
describe('stripSchedule', () => {
  const lead = 'I can set that up. Confirm it below.';

  test('removes a closed schedule fence and keeps the prose', () => {
    expect(stripSchedule(block({ kind: 'daily', at: '08:00' }))).toBe(lead);
    expect(stripSchedule('Before.\n\n```schedule\n{"a": 1}\n```\n\nAfter.')).toBe('Before.\n\n\nAfter.');
  });

  test('removes an unclosed fence to the end', () => {
    expect(stripSchedule('Sure.\n\n```schedule\n{"instruction": "x",\n\nmore')).toBe('Sure.');
  });

  test('removes an invalid block and every one of two blocks', () => {
    expect(stripSchedule(scheduleAnswer('{"instruction": '))).toBe(lead);
    const two = `${block({ kind: 'hourly' })}\n${block({ kind: 'hourly' })}`;
    expect(stripSchedule(two)).toBe(`${lead}\n\n${lead}`);
  });

  test('leaves text with no schedule fence unchanged', () => {
    for (const text of ['Plain answer.\n\n', 'a\n```js\n{"rule": 1}\n```\n', '', 'schedule ```schedule inline']) {
      expect(stripSchedule(text)).toBe(text);
    }
    expect(stripSchedule(undefined)).toBe('');
  });

  test('a block-only answer becomes empty text', () => {
    expect(stripSchedule('```schedule\n{"instruction": "x"}\n```\n')).toBe('');
  });
});
