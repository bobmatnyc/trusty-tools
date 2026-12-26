/**
 * Tests for the Savings view's figures and states (#11038).
 *
 * Why: "unavailable", "compression off" and a real zero must read as three
 * different things, and an unknown saving must never read as 0.
 * What: `savingsTrend.js` directly, then the markup rules `node --test` can
 * check without mounting Svelte: the view has a table and only Foundry tokens.
 *
 * Run: `node --test src/savingsTrend.test.js` from `crates/trusty-console/ui`.
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { dayRows, failureMessage, savedText, savingsState, surfaceRows } from './savingsTrend.js';

const SRC_DIR = dirname(fileURLToPath(import.meta.url));

const figures = (rows, tokens, saved, unknown = 0) => ({
  compress_rows: rows,
  tokens_compressed: tokens,
  tokens_saved: saved,
  unknown_saved_rows: unknown,
});

/** A two-day answer whose second day carries `tm`. */
function trend(tm, rewrite = { state: 'on', as_of: '2026-11-20' }) {
  return {
    days: [
      { day: '2026-11-19', surfaces: { tm: figures(0, 0, 0) }, opportunity_partial: false },
      { day: '2026-11-20', surfaces: { tm }, opportunity_partial: true },
    ],
    totals: { tm },
    rewrite,
  };
}

const OFF = { state: 'off', as_of: '2026-11-20' };

test('unavailable, off and a real zero are three states', () => {
  assert.equal(savingsState(trend(figures(3, 100, 40))).kind, 'rows');
  assert.equal(savingsState(trend(figures(0, 0, 0))).kind, 'zero');
  assert.equal(savingsState(trend(figures(0, 0, 0), OFF)).kind, 'off');
  for (const answer of [null, {}, { days: [], totals: {} }]) {
    assert.equal(savingsState(answer).kind, 'unavailable', JSON.stringify(answer));
  }
  const unreadable = { ...trend(figures(0, 0, 0), OFF), read_errors: ['savings ledger: denied'] };
  const state = savingsState(unreadable);
  assert.equal(state.kind, 'unavailable', 'an unreadable ledger is no zero and not "off"');
  assert.match(state.message, /savings ledger: denied/);

  const messages = [null, trend(figures(0, 0, 0)), trend(figures(0, 0, 0), OFF)].map(
    (t) => savingsState(t).message,
  );
  assert.equal(new Set(messages).size, 3, 'each state says its own words');
});

test('off keeps the older rows on the page', () => {
  const state = savingsState(trend(figures(3, 100, 40), OFF));
  assert.equal(state.kind, 'off');
  assert.equal(state.hasRows, true);
  assert.match(state.message, /off/);
  assert.match(state.message, /2026-11-20/);
});

test('an unknown saving reads as unknown, a part-known one as at least', () => {
  assert.equal(savedText({ saved: null, unknown: 2 }), 'unknown');
  assert.equal(savedText({ saved: 1200, unknown: 1 }), 'at least 1,200');
  assert.equal(savedText({ saved: 1200, unknown: 0 }), '1,200');
  assert.equal(savedText({ saved: 0, unknown: 0 }), '0');
});

test('a day adds its surfaces and keeps unknown apart from zero', () => {
  const answer = trend(figures(2, 100, null, 2));
  let [zero, unknown] = dayRows(answer);
  assert.deepEqual([zero.day, zero.rows, zero.saved, zero.partial], ['2026-11-19', 0, 0, false]);
  assert.deepEqual([unknown.rows, unknown.saved, unknown.unknown], [2, null, 2]);
  assert.equal(unknown.partial, true);

  answer.days[1].surfaces.tcode = figures(1, 50, 20);
  [zero, unknown] = dayRows(answer);
  assert.deepEqual([unknown.rows, unknown.tokens, unknown.saved, unknown.unknown], [3, 150, 20, 2]);
  assert.deepEqual([zero.height, unknown.height], [0, 100], 'bars scale to the busiest day');
});

test('totals are listed per surface', () => {
  const answer = trend(figures(2, 100, 40));
  answer.totals.tcode = figures(1, 50, null, 1);
  assert.deepEqual(
    surfaceRows(answer).map((r) => [r.name, r.rows, savedText(r)]),
    [
      ['tm', 2, '40'],
      ['tcode', 1, 'unknown'],
    ],
  );
});

test('a failed answer keeps the hint and always says something', () => {
  assert.equal(failureMessage(503, { hint: 'upgrade trusty-mpm' }), 'upgrade trusty-mpm.');
  for (const status of [500, 502, 503]) {
    assert.match(failureMessage(status, null), /savings/);
  }
});

test('the view has a table of the figures and uses tokens only', () => {
  const view = readFileSync(join(SRC_DIR, 'SavingsTab.svelte'), 'utf8');
  assert.match(view, /<table/);
  assert.match(view, /<caption/);
  assert.match(view, /class="foundry/);
  const style = view.slice(view.indexOf('<style>'));
  assert.doesNotMatch(style, /#[0-9a-f]{3,8}\b|rgba?\(|hsl/i, 'a colour outside the tokens');
  assert.doesNotMatch(view, /usd|cost|\$\d/i, 'tokens and rows only, no money');
});
