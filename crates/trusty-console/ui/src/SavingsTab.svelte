<!--
  The Savings view: tool-output compression over the last 14 days (#11038).

  Why: the owner wants to see the savings trend without running
  `tm savings status`. The figures are the daemon's, so they equal that command.
  What: one `GET /api/console/savings` per load and per Refresh. Unavailable,
  switched off and zero each have their own badge and sentence. The bars show
  rows per day with the count above each one; the table below holds the same
  figures as text. Tokens and rows only.
  Test: `savingsTrend.test.js`; `consoleNav.test.js` covers the address and the
  header action.
-->
<script>
  import { onMount } from 'svelte';
  import Badge from './Badge.svelte';
  import RefreshHeader from './RefreshHeader.svelte';
  import StatCard from './StatCard.svelte';
  import {
    countText,
    dayRows,
    failureMessage,
    savedText,
    savingsState,
    surfaceRows,
    windowTotal,
  } from './savingsTrend.js';

  const DAYS = 14;

  let trend = $state(null);
  let error = $state(null);
  let loading = $state(true);
  let refreshing = $state(false);

  /** Read the trend. A failure drops the old figures: they are not current. */
  async function load() {
    if (refreshing) return;
    refreshing = true;
    try {
      const resp = await fetch(`/api/console/savings?days=${DAYS}`);
      const body = await resp.json().catch(() => null);
      trend = resp.ok ? body : null;
      error = resp.ok ? null : failureMessage(resp.status, body);
    } catch {
      trend = null;
      error = 'The console did not answer.';
    } finally {
      loading = false;
      refreshing = false;
    }
  }

  onMount(load);

  let status = $derived(savingsState(trend));
  let days = $derived(dayRows(trend));
  let surfaces = $derived(surfaceRows(trend));
  let total = $derived(windowTotal(trend));
  let anyPartial = $derived(days.some((day) => day.partial));
  let anyUnknown = $derived(total.unknown > 0);
</script>

<div class="foundry savings">
  <RefreshHeader title="Savings" onRefresh={load} {refreshing} />

  {#if loading}
    <p class="note" role="status">Reading the savings…</p>
  {:else if status.kind === 'unavailable'}
    <div class="notice" role="alert">
      <Badge tone="danger">Unavailable</Badge>
      <span>{error ?? status.message}</span>
    </div>
  {:else}
    {#if status.kind === 'off'}
      <div class="notice" role="status">
        <Badge tone="warning">Compression off</Badge>
        <span>{status.message}</span>
      </div>
    {:else if status.kind === 'zero'}
      <div class="notice" role="status">
        <Badge tone="muted">No rows</Badge>
        <span>{status.message}</span>
      </div>
    {/if}

    {#if status.hasRows}
      <div class="stat-grid">
        <StatCard
          label="Tokens saved"
          value={savedText(total)}
          meta="last {days.length} days"
          accent
        />
        <StatCard
          label="Tokens compressed"
          value={countText(total.tokens)}
          meta="tool output before compression"
        />
        <StatCard label="Compressed results" value={countText(total.rows)} meta="ledger rows" />
      </div>

      <!-- The table below carries the same figures, so the bars are hidden from
           a screen reader instead of being read twice. -->
      <div class="card">
        <div class="card-header">Compressed results per day</div>
        <div class="bars" aria-hidden="true">
          {#each days as day (day.day)}
            <div class="slot">
              <span class="count">{countText(day.rows)}</span>
              <span class="track"><span class="bar" style="height: {day.height}%"></span></span>
              <span class="date">{day.day.slice(5)}</span>
            </div>
          {/each}
        </div>
      </div>
    {/if}

    <div class="scroll">
      <table class="table">
        <caption>Per day (UTC), newest first</caption>
        <thead>
          <tr>
            <th scope="col">Day</th>
            <th scope="col" class="num">Rows</th>
            <th scope="col" class="num">Tokens compressed</th>
            <th scope="col" class="num">Tokens saved</th>
          </tr>
        </thead>
        <tbody>
          {#each days.toReversed() as day (day.day)}
            <tr>
              <th scope="row" class="day">
                {day.day}
                {#if day.partial}<Badge tone="info">Partial</Badge>{/if}
              </th>
              <td class="num">{countText(day.rows)}</td>
              <td class="num">{countText(day.tokens)}</td>
              <td class="num">{savedText(day)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>

    {#if surfaces.length > 1}
      <div class="scroll">
        <table class="table">
          <caption>Per product, last {days.length} days</caption>
          <thead>
            <tr>
              <th scope="col">Product</th>
              <th scope="col" class="num">Rows</th>
              <th scope="col" class="num">Tokens compressed</th>
              <th scope="col" class="num">Tokens saved</th>
            </tr>
          </thead>
          <tbody>
            {#each surfaces as surface (surface.name)}
              <tr>
                <th scope="row" class="day">{surface.name}</th>
                <td class="num">{countText(surface.rows)}</td>
                <td class="num">{countText(surface.tokens)}</td>
                <td class="num">{savedText(surface)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}

    {#if anyUnknown}
      <p class="note">
        {countText(total.unknown)} of {countText(total.rows)} rows do not say what they saved. Their days
        read “unknown” or “at least”.
      </p>
    {/if}
    {#if anyPartial}
      <p class="note">
        Partial: the hook dropped some dry-run rows that day. The figures here are not affected.
      </p>
    {/if}
  {/if}
</div>

<style>
  .savings {
    min-width: 0;
    font-family: var(--trusty-font);
    color: var(--trusty-text-primary);
  }
  .notice {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--trusty-space-3);
    padding: var(--trusty-space-4);
    margin-bottom: var(--trusty-space-5);
    font-size: var(--trusty-fs-sm);
    background: var(--trusty-card-bg);
    border: 1.5px solid var(--trusty-border);
    border-radius: var(--trusty-radius);
  }
  .bars {
    display: flex;
    gap: var(--trusty-space-1);
    padding: var(--trusty-space-4);
    overflow-x: auto;
  }
  .slot {
    flex: 1 0 2.6rem;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--trusty-space-1);
    font-family: var(--trusty-mono);
    font-size: var(--trusty-fs-xs);
  }
  .track {
    display: flex;
    align-items: flex-end;
    width: 100%;
    height: 8rem;
    border-bottom: 1.5px solid var(--trusty-border-strong);
  }
  .bar {
    width: 100%;
    background: var(--trusty-accent);
    border-radius: var(--trusty-radius-sm) var(--trusty-radius-sm) 0 0;
  }
  .date {
    color: var(--trusty-text-secondary);
  }
  .scroll {
    margin-top: var(--trusty-space-5);
    overflow-x: auto;
  }
  caption {
    padding-bottom: var(--trusty-space-2);
    text-align: left;
    font-family: var(--trusty-display);
    font-weight: 700;
  }
  .table .num {
    text-align: right;
  }
  .table td.num {
    font-family: var(--trusty-mono);
  }
  .table .day {
    font: 400 var(--trusty-fs-sm) var(--trusty-mono);
    letter-spacing: normal;
    text-transform: none;
    color: var(--trusty-text-primary);
    border-bottom-color: var(--trusty-surface-raised);
  }
  .note {
    margin: var(--trusty-space-3) 0 0;
    font-size: var(--trusty-fs-sm);
    color: var(--trusty-text-secondary);
  }
</style>
