import { describe, expect, test } from 'vitest';
import { askedAt, dayKey, dayLabel, dayRows, timeOfDay, toDate } from './day.js';

// #13112: a fixed zone and a fixed "now", so the labels never depend on the host.
const opts = { timeZone: 'America/New_York', locale: 'en-US', now: new Date('2026-12-09T15:00:00Z') };

describe('day grouping', () => {
  test('a turn exactly at local midnight opens the new day', () => {
    const midnight = toDate('2026-12-09T05:00:00Z'); // 00:00 in New York
    const before = toDate('2026-12-09T04:59:00Z'); // 23:59 the day before
    expect(dayKey(midnight, opts.timeZone)).toBe('2026-12-09');
    expect(dayKey(before, opts.timeZone)).toBe('2026-12-08');
    expect(dayLabel(midnight, opts)).toBe('Today');
    expect(dayLabel(before, opts)).toBe('Yesterday');
    expect(timeOfDay(midnight, opts)).toBe('12:00 AM');
  });

  test('an older day shows a short date, with the year only for another year', () => {
    expect(dayLabel(toDate('2026-12-01T15:00:00Z'), opts)).toBe('Tue, Dec 1');
    expect(dayLabel(toDate('2025-12-01T15:00:00Z'), opts)).toBe('Mon, Dec 1, 2025');
  });

  test('two turns on different days get one separator each; same-day turns share one', () => {
    const turns = [
      { at: '2026-12-07T14:00:00Z', question: 'a' },
      { at: '2026-12-07T20:30:00Z', question: 'b' },
      { at: '2026-12-09T05:00:00Z', question: 'c' },
    ];
    const rows = dayRows(turns, opts);
    expect(rows.map((r) => r.sep ?? r.turn.question + ' ' + r.time)).toEqual([
      'Mon, Dec 7',
      'a 9:00 AM',
      'b 3:30 PM',
      'Today',
      'c 12:00 AM',
    ]);
  });

  test('epoch seconds read the same as RFC 3339; an unreadable time opens no day', () => {
    expect(toDate(1765256400).toISOString()).toBe('2025-12-09T05:00:00.000Z');
    expect(toDate('not a time')).toBeNull();
    expect(toDate(undefined)).toBeNull();
    const rows = dayRows([{ at: '', question: 'x' }], opts);
    expect(rows).toEqual([{ turn: { at: '', question: 'x' }, time: '', when: '' }]);
  });

  // #13112 slice 1b: an ask at 23:59 answered after midnight belongs to the day it was asked.
  test('grouping and time use asked_at when the turn carries one', () => {
    const turns = [
      { asked_at: '2026-12-09T04:59:00Z', at: '2026-12-09T05:01:00Z', question: 'late' },
      { asked_at: '2026-12-09T14:00:00Z', at: '2026-12-09T14:00:05Z', question: 'next' },
    ];
    const rows = dayRows(turns, opts);
    expect(rows.map((r) => r.sep ?? r.turn.question + ' ' + r.time)).toEqual([
      'Yesterday',
      'late 11:59 PM',
      'Today',
      'next 9:00 AM',
    ]);
    expect(rows[1].when).toBe('2026-12-09T04:59:00Z');
  });

  test('a turn without a readable asked_at falls back to at', () => {
    const old = { at: '2026-12-09T05:01:00Z', question: 'old' };
    const bad = { asked_at: 'garbage', at: '2026-12-09T05:02:00Z', question: 'bad' };
    expect(askedAt(old)).toBe(old.at);
    expect(askedAt(bad)).toBe(bad.at);
    const rows = dayRows([old, bad], opts);
    expect(rows.map((r) => r.sep ?? r.turn.question + ' ' + r.time)).toEqual([
      'Today',
      'old 12:01 AM',
      'bad 12:02 AM',
    ]);
  });
});
