/**
 * The Savings view's model: which state the answer is in, and its figures as
 * rows and text (#11038).
 *
 * Why: no answer, compression switched off and a real zero look alike as bare
 * numbers, and an unknown saving must never read as 0. Keeping that judgement
 * in a plain module lets `node --test` check it.
 * What: pure functions over the JSON of `GET /api/console/savings`. Tokens and
 * rows only.
 * Test: `savingsTrend.test.js`.
 */

const number = new Intl.NumberFormat('en-US');

/** Add one surface's figures to a running row. */
function add(row, figures) {
  row.rows += figures?.compress_rows ?? 0;
  row.tokens += figures?.tokens_compressed ?? 0;
  row.unknown += figures?.unknown_saved_rows ?? 0;
  row.known += figures?.tokens_saved ?? 0;
  return row;
}

/** The figures of several surfaces as one row; `saved` null means unknown. */
function sum(surfaces) {
  const { known, ...row } = Object.values(surfaces ?? {}).reduce(add, {
    rows: 0,
    tokens: 0,
    unknown: 0,
    known: 0,
  });
  return { ...row, saved: row.unknown > 0 && row.unknown === row.rows ? null : known };
}

/**
 * The state of an answer, and the sentence the page shows for it.
 *
 * `kind` is `unavailable` (no figures: never a zero), `off` (compression is
 * switched off; older rows may still be there), `zero` (on or not known to be
 * off, and nothing was compressed) or `rows`.
 *
 * @returns {{ kind: string, message: string, hasRows: boolean }}
 */
export function savingsState(trend) {
  if (trend?.read_errors?.length) {
    return {
      kind: 'unavailable',
      message: `The savings could not be read (${trend.read_errors.join('; ')}).`,
      hasRows: false,
    };
  }
  if (!trend?.days?.length || !trend.totals?.tm) {
    return { kind: 'unavailable', message: 'There is no savings answer.', hasRows: false };
  }
  const hasRows = sum(trend.totals).rows > 0;
  if (trend.rewrite?.state === 'off') {
    const seen = trend.rewrite.as_of ? `, as of ${trend.rewrite.as_of}` : '';
    const rows = hasRows
      ? 'The rows below are from before that or from other callers.'
      : 'No tool output was compressed in this period.';
    return { kind: 'off', message: `Compression is switched off${seen}. ${rows}`, hasRows };
  }
  if (!hasRows) {
    return {
      kind: 'zero',
      message: 'No tool output was compressed in this period: 0 rows, 0 tokens saved.',
      hasRows,
    };
  }
  return { kind: 'rows', message: '', hasRows };
}

/** Tokens saved as text: a figure, a minimum, or `unknown`. */
export function savedText({ saved, unknown }) {
  if (saved === null || saved === undefined) return 'unknown';
  return `${unknown > 0 ? 'at least ' : ''}${number.format(saved)}`;
}

/** A count with thousands separators. */
export function countText(count) {
  return number.format(count);
}

/**
 * One row per day, oldest first, all surfaces added.
 *
 * `height` is the day's rows as a percentage of the busiest day's; `partial`
 * says the hook dropped dry-run rows that day.
 */
export function dayRows(trend) {
  const rows = (trend?.days ?? []).map((day) => ({
    day: day.day,
    partial: day.opportunity_partial === true,
    ...sum(day.surfaces),
  }));
  const most = Math.max(1, ...rows.map((row) => row.rows));
  return rows.map((row) => ({ ...row, height: (row.rows / most) * 100 }));
}

/** The window's figures per writing surface, tm first. */
export function surfaceRows(trend) {
  return Object.entries(trend?.totals ?? {})
    .map(([name, figures]) => ({ name, ...sum({ [name]: figures }) }))
    .sort((a, b) => (b.name === 'tm') - (a.name === 'tm') || a.name.localeCompare(b.name));
}

/** The whole window as one row. */
export function windowTotal(trend) {
  return sum(trend?.totals);
}

/** Why a request failed: the route's hint, else the family of the status. */
export function failureMessage(status, body) {
  if (body?.hint) return `${body.hint}.`;
  if (status === 502 || status === 503) {
    return 'trusty-mpm did not answer, so the savings are not known.';
  }
  return `The savings request failed (HTTP ${status}).`;
}
