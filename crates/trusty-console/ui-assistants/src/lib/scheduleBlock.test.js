// See #13112 slice 4: the ```schedule block parser, validator and exclusion.
import { describe, expect, test } from 'vitest';
import { scheduleAnswer } from './fake.js';
import {
  MULTI_DAY,
  NOT_UNDERSTOOD,
  describeRule,
  mentionsMessages,
  parseSchedule,
  scheduleAllowed,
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
    ['a tz key', block({ kind: 'daily', at: '08:00' }, { tz: 'Europe/Berlin' })],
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
    ['Check the build', false],
  ])('%s -> %s', (instruction, want) => {
    expect(mentionsMessages(instruction)).toBe(want);
  });
});
