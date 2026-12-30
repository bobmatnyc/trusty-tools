/**
 * How one palace row reads on the Memory tab (#6372).
 *
 * Why: the tab used to branch on `cached === false` and print `—` for every
 * count, which on a host with 94 palaces and 2 resident meant 92 populated
 * palaces looked empty. trusty-memory now reports real counts for a closed
 * palace too, and says which of three ways it got them, so the row has to
 * branch on `stats_source` instead. Keeping that decision here — rather than
 * inline in the template — is what makes it testable without a browser, and
 * keeps the "unknown" case from silently becoming the "zero" case again.
 *
 * What: pure functions over one entry of `report.metrics.palaces`, and three
 * over `report.metrics` itself for the stat cards and the roster (#14646). No
 * fetch, no DOM.
 * Test: `palaceRows.test.js` — run `node --test src/palaceRows.test.js` from
 * `crates/trusty-console/ui`.
 */

import { formatLastUsed, lastUsedAt, lastUsedTitle } from './lastUsed.js';

/** What the cell shows when a count could not be read at all. */
export const UNKNOWN = '—';

/**
 * Where a row's counts came from, normalised across schema versions.
 *
 * A trusty-memory older than metrics schema 3 sends no `stats_source`; its
 * `cached: false` rows genuinely had no counts, so they map to `unavailable`
 * and keep rendering as they did before rather than claiming a zero.
 *
 * Returns one of `'cache'`, `'disk'`, `'unavailable'`.
 */
export function statsSource(palace) {
  if (!palace) return 'unavailable';
  if (palace.stats_source) return palace.stats_source;
  return palace.cached === false ? 'unavailable' : 'cache';
}

/**
 * The text for one count cell.
 *
 * A number renders as itself, whatever the source — a palace read off disk is
 * as real as one read from the cache. Only a missing count renders as
 * [`UNKNOWN`], and `null` is how trusty-memory spells "could not read this",
 * which is deliberately distinct from `0`.
 */
export function countCell(palace, field) {
  const value = palace?.[field];
  return typeof value === 'number' ? String(value) : UNKNOWN;
}

/**
 * The badge, if any, that explains a row's source.
 *
 * `null` for a cache-resident row: a badge on every row is a badge nobody
 * reads. A disk row is normal and says so quietly; an unavailable row is the
 * only one that carries a warning, and its `title` is the daemon's own reason
 * when it sent one.
 */
export function sourceBadge(palace) {
  switch (statsSource(palace)) {
    case 'cache':
      return null;
    case 'disk':
      return {
        label: 'on disk',
        title: 'Counted from the palace files without opening the palace.',
      };
    default:
      return {
        label: 'unreadable',
        title:
          palace?.stats_error ??
          'Counts could not be read from this palace right now.',
      };
  }
}

/**
 * The text for one aggregate figure in the stat cards (#14646).
 *
 * A trusty-memory reply that ran out of time sends `null` for a total it did
 * not finish. That is unknown, not zero, so it renders as [`UNKNOWN`]: the
 * same rule `countCell` applies to a row.
 */
export function totalCell(metrics, field) {
  const value = metrics?.[field];
  return typeof value === 'number' ? String(value) : UNKNOWN;
}

/**
 * The "counted / total" palace figure (#14646).
 *
 * A daemon older than metrics schema 3 sends no `counted_palace_count`, so
 * the cached count stands in for it. A `null` count, sent by a reply that
 * ran out of time, renders as [`UNKNOWN`] and never falls back to another
 * figure.
 */
export function palaceTally(metrics) {
  const counted =
    metrics && 'counted_palace_count' in metrics
      ? metrics.counted_palace_count
      : metrics?.cached_palace_count;
  return {
    counted: typeof counted === 'number' ? String(counted) : UNKNOWN,
    total: totalCell(metrics, 'palace_count'),
  };
}

/** What the roster says when the daemon finished a listing with no palaces. */
export const PALACES_NONE = 'No palaces found.';

/** What the roster says when the daemon did not finish listing palaces. */
export const PALACES_UNKNOWN =
  'Palaces unknown: trusty-memory did not finish listing them in time.';

/**
 * Which roster the tab renders (#14646).
 *
 * A reply that did not finish its listing (a busy collection, the deadline, a
 * listing error) sends `palaces: null`. That is unknown, not an empty store,
 * so it must not read "No palaces found.". `[]` is a finished, empty listing;
 * a missing key is a daemon too old to send one, and keeps its old reading.
 *
 * Returns `{ state: 'rows', rows }`, `{ state: 'unknown', message }` or
 * `{ state: 'empty', message }`.
 */
export function palaceRoster(metrics) {
  const palaces = metrics?.palaces;
  if (Array.isArray(palaces) && palaces.length > 0) {
    return { state: 'rows', rows: palaces };
  }
  if (palaces === null) return { state: 'unknown', message: PALACES_UNKNOWN };
  return { state: 'empty', message: PALACES_NONE };
}

/** What a Last Used cell shows when the row's usage was not read. */
export const USAGE_UNKNOWN = 'unknown';

/** Hover text for a [`USAGE_UNKNOWN`] cell. */
export const USAGE_UNKNOWN_TITLE =
  'Not read: trusty-memory ran out of time before it read this palace.';

/**
 * Whether trusty-memory did not read this row's usage (#14646).
 *
 * A read row always carries a number in `disk_bytes`, and a null
 * `last_used_unix` there means "never used". A row whose usage was not read
 * carries `disk_bytes: null` too, and only that pair means unknown. A row
 * with no `disk_bytes` key comes from a daemon older than metrics schema 5,
 * and its null stamp keeps meaning "never".
 */
export function usageUnread(palace) {
  return palace?.disk_bytes === null && lastUsedAt(palace) === null;
}

/** The Last Used cell for a palace row: "unknown" when not read, else as before. */
export function palaceLastUsedCell(palace, now) {
  if (usageUnread(palace)) return USAGE_UNKNOWN;
  return now === undefined ? formatLastUsed(palace) : formatLastUsed(palace, now);
}

/** The Last Used cell's `title`, matching [`palaceLastUsedCell`]. */
export function palaceLastUsedTitle(palace) {
  return usageUnread(palace) ? USAGE_UNKNOWN_TITLE : lastUsedTitle(palace);
}
