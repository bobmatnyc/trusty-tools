/**
 * Tests for the Memory tab's per-palace row rendering (#6372).
 *
 * Run: `node --test src/palaceRows.test.js` from `crates/trusty-console/ui`.
 * No test runner is installed in this package; `node --test` is built in.
 */

import test from 'node:test';
import assert from 'node:assert/strict';

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import {
  PALACES_NONE,
  PALACES_UNKNOWN,
  UNKNOWN,
  USAGE_UNKNOWN,
  USAGE_UNKNOWN_TITLE,
  countCell,
  palaceLastUsedCell,
  palaceLastUsedTitle,
  palaceRoster,
  palaceTally,
  sourceBadge,
  statsSource,
  totalCell,
} from './palaceRows.js';
import { NEVER, NEVER_TITLE } from './lastUsed.js';

test('a palace counted off disk shows its real numbers, not a dash', () => {
  // The defect this prevents (#6372): the tab printed `—` for every row whose
  // `cached` was false, so 92 populated palaces read as empty.
  const disk = {
    id: 'acme',
    cached: false,
    stats_source: 'disk',
    drawer_count: 412,
    vector_count: 400,
    room_count: 6,
    kg_triple_count: 1200,
  };
  assert.equal(countCell(disk, 'drawer_count'), '412');
  assert.equal(countCell(disk, 'vector_count'), '400');
  assert.equal(countCell(disk, 'room_count'), '6');
  assert.equal(countCell(disk, 'kg_triple_count'), '1200');
});

test('a zero count is a zero, and an unreadable count is a dash', () => {
  const empty = { stats_source: 'disk', drawer_count: 0 };
  assert.equal(countCell(empty, 'drawer_count'), '0');

  const unreadable = { stats_source: 'unavailable', drawer_count: null };
  assert.equal(countCell(unreadable, 'drawer_count'), UNKNOWN);
});

test('rooms are a column the row can render', () => {
  // Rooms were absent from the payload entirely before #6372.
  assert.equal(countCell({ stats_source: 'cache', room_count: 3 }, 'room_count'), '3');
  assert.equal(countCell({ stats_source: 'cache' }, 'room_count'), UNKNOWN);
});

test('a pre-schema-3 daemon still renders its uncached rows as unknown', () => {
  // A console newer than its trusty-memory sees no `stats_source`. Reading the
  // old `cached: false` (which really did carry no counts) as `disk` would
  // print that daemon's placeholder zeros as if they were measurements.
  const legacy = { cached: false, drawer_count: 0 };
  assert.equal(statsSource(legacy), 'unavailable');
  assert.equal(sourceBadge(legacy).label, 'unreadable');

  const legacyCached = { cached: true, drawer_count: 7 };
  assert.equal(statsSource(legacyCached), 'cache');
  assert.equal(sourceBadge(legacyCached), null);
});

test('only the unreadable row carries a warning, and it quotes the daemon', () => {
  assert.equal(sourceBadge({ stats_source: 'cache' }), null);
  assert.equal(sourceBadge({ stats_source: 'disk' }).label, 'on disk');

  const badge = sourceBadge({
    stats_source: 'unavailable',
    stats_error: 'kg.redb is not readable: Database already open.',
  });
  assert.equal(badge.label, 'unreadable');
  assert.ok(
    badge.title.includes('kg.redb'),
    `the badge must carry the daemon's own reason: ${badge.title}`,
  );
});

test('a missing entry never claims to be counted', () => {
  assert.equal(statsSource(undefined), 'unavailable');
  assert.equal(countCell(undefined, 'drawer_count'), UNKNOWN);
});

test('a total the daemon did not finish shows unknown, not zero (#14646)', () => {
  // A partial reply nulls every total whose count did not finish.
  const partial = { partial: true, total_drawers: null, total_vectors: null };
  assert.equal(totalCell(partial, 'total_drawers'), UNKNOWN);
  assert.equal(totalCell(partial, 'total_vectors'), UNKNOWN);
  assert.equal(totalCell({ total_drawers: 0 }, 'total_drawers'), '0');
  assert.equal(totalCell(undefined, 'total_drawers'), UNKNOWN);
});

test('the palace tally is unknown for a partial reply, not 0/N (#14646)', () => {
  assert.deepEqual(
    palaceTally({ counted_palace_count: null, cached_palace_count: null, palace_count: 151 }),
    { counted: UNKNOWN, total: '151' },
  );
  assert.deepEqual(
    palaceTally({ counted_palace_count: null, cached_palace_count: null, palace_count: null }),
    { counted: UNKNOWN, total: UNKNOWN },
  );
  assert.deepEqual(
    palaceTally({ counted_palace_count: 150, cached_palace_count: 3, palace_count: 151 }),
    { counted: '150', total: '151' },
  );
  // A pre-schema-3 daemon sends no counted figure; the cached one stands in.
  assert.deepEqual(palaceTally({ cached_palace_count: 2, palace_count: 94 }), {
    counted: '2',
    total: '94',
  });
});

test('the Memory tab defaults no metric to zero (#14646)', () => {
  const source = readFileSync(
    fileURLToPath(new URL('./MemoryTab.svelte', import.meta.url)),
    'utf8',
  );
  const zeroDefaults = source.match(/metrics\?\.\w+\s*\?\?\s*0\b/g) ?? [];
  assert.deepEqual(zeroDefaults, [], 'a missing figure must render as unknown');
});

test('an unfinished palace listing reads unknown, a finished empty one reads none (#14646)', () => {
  // A reply that did not finish its listing sends `palaces: null`.
  const unknown = palaceRoster({ partial: true, palaces: null });
  assert.equal(unknown.state, 'unknown');
  assert.equal(unknown.message, PALACES_UNKNOWN);
  assert.ok(PALACES_UNKNOWN.includes('unknown'), PALACES_UNKNOWN);
  assert.notEqual(PALACES_UNKNOWN, PALACES_NONE);

  // A finished listing of an empty store still says so.
  assert.deepEqual(palaceRoster({ palaces: [] }), {
    state: 'empty',
    message: 'No palaces found.',
  });
  // A daemon too old to send the key keeps its old reading.
  assert.equal(palaceRoster({}).state, 'empty');

  const rows = [{ id: 'a' }];
  assert.deepEqual(palaceRoster({ palaces: rows }), { state: 'rows', rows });
});

test('a row whose usage was not read shows unknown, a never-used row shows never (#14646)', () => {
  const NOW = 1_700_000_000;
  // Usage not read: the daemon nulls both the stamp and the size.
  const unread = { id: 'a', last_used_unix: null, disk_bytes: null };
  assert.equal(palaceLastUsedCell(unread, NOW), USAGE_UNKNOWN);
  assert.equal(USAGE_UNKNOWN, 'unknown');
  assert.equal(palaceLastUsedTitle(unread), USAGE_UNKNOWN_TITLE);

  // Usage read, never used: the size is a number and the stamp is null.
  const never = { id: 'b', last_used_unix: null, disk_bytes: 4096 };
  assert.equal(palaceLastUsedCell(never, NOW), NEVER);
  assert.equal(palaceLastUsedTitle(never), NEVER_TITLE);

  // A daemon older than schema 5 sends no size; its null stamp stays "never".
  assert.equal(palaceLastUsedCell({ id: 'c', last_used_unix: null }, NOW), NEVER);

  const used = { id: 'd', last_used_unix: NOW - 300, disk_bytes: 4096 };
  assert.equal(palaceLastUsedCell(used, NOW), '5m ago');
});

test('the Memory tab renders the roster and Last Used through the unknown-aware helpers (#14646)', () => {
  const source = readFileSync(
    fileURLToPath(new URL('./MemoryTab.svelte', import.meta.url)),
    'utf8',
  );
  assert.ok(
    !source.includes('No palaces found.'),
    'the empty message comes from palaceRoster, so a null list cannot print it',
  );
  assert.ok(source.includes('{roster.message}'), 'the roster message is rendered');
  assert.ok(
    !/formatLastUsed\(p\)|lastUsedTitle\(p\)/.test(source),
    'a palace row must not read its stamp without the unread check',
  );
  assert.ok(source.includes('palaceLastUsedCell(p)'), 'Last Used cell');
  assert.ok(source.includes('palaceLastUsedTitle(p)'), 'Last Used title');
});
