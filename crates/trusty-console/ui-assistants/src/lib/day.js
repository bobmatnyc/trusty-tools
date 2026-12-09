/*
 * Why: #13112 — the history shows a date separator before each local calendar
 * day and a local time on each turn, drawn from the stored `at` alone, so a
 * reload shows the same thing.
 * What: `dayKey`, `dayLabel` and `timeOfDay` over an RFC 3339 string or epoch
 * seconds, in `timeZone` (default: the browser's zone); `dayRows(turns)`
 * interleaves `{ sep }` rows with `{ turn, time }` rows. A turn with no
 * readable `at` keeps its place, shows no time and opens no day.
 * Test: `src/lib/day.test.js`, `src/App.test.js` ("day separators").
 */

/** `at` as a Date: a number is epoch seconds, a string RFC 3339; else null. */
export function toDate(at) {
  const ms = typeof at === 'number' ? at * 1000 : typeof at === 'string' && at ? Date.parse(at) : NaN;
  return Number.isFinite(ms) ? new Date(ms) : null;
}

/** The calendar day of `date` in `timeZone`, as `YYYY-MM-DD`. */
export function dayKey(date, timeZone) {
  return new Intl.DateTimeFormat('en-CA', { timeZone, year: 'numeric', month: '2-digit', day: '2-digit' }).format(date);
}

/** The day before a `YYYY-MM-DD` key. */
function dayBefore(key) {
  const [y, m, d] = key.split('-').map(Number);
  return new Date(Date.UTC(y, m - 1, d - 1)).toISOString().slice(0, 10);
}

/** "Today", "Yesterday", else a short date (with the year when it is not this year's). */
export function dayLabel(date, { now = new Date(), timeZone, locale } = {}) {
  const key = dayKey(date, timeZone);
  const today = dayKey(now, timeZone);
  if (key === today) return 'Today';
  if (key === dayBefore(today)) return 'Yesterday';
  const opts = { timeZone, weekday: 'short', month: 'short', day: 'numeric' };
  if (key.slice(0, 4) !== today.slice(0, 4)) opts.year = 'numeric';
  return date.toLocaleDateString(locale, opts);
}

/** The local time of day, e.g. "9:05 AM". */
export function timeOfDay(date, { timeZone, locale } = {}) {
  return date.toLocaleTimeString(locale, { timeZone, hour: 'numeric', minute: '2-digit' });
}

/** Turns in order, with a `{ sep, key }` row before the first turn of each day. */
export function dayRows(turns, opts = {}) {
  const rows = [];
  let last = null;
  for (const turn of turns) {
    const date = toDate(turn?.at);
    if (date) {
      const key = dayKey(date, opts.timeZone);
      if (key !== last) rows.push({ sep: dayLabel(date, opts), key });
      last = key;
    }
    rows.push({ turn, time: date ? timeOfDay(date, opts) : '' });
  }
  return rows;
}
