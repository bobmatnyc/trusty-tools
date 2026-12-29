<script>
  /*
   * Why: #13112 slice 4 — an answer that proposes a scheduled task shows a
   * confirm card; the plan exists only after the owner clicks Create, and a
   * card shown again after a reload must not make the same plan twice.
   * What: given a parsed schedule (`lib/scheduleBlock.js`), it shows the
   * instruction verbatim, the rule in plain words, "Times are in <zone>"
   * (the zone the block names, else the browser's; #14325), and "Drafts only, never sends" when the instruction touches mail or
   * messages. Before Create is offered it reads the instance's plan list: a
   * plan in any state but deleted with the same instruction, an equal rule and
   * the zone shown (one in another zone is named beside Create; #14325) shows its status (`scheduledStatus`, e.g. "Already scheduled (plan <id>)"
   * or "Ran on <time> (plan <id>)") and no Create; a list that cannot be read shows
   * why and keeps Create off (fail closed). Create posts
   * `{instruction, rule, title?, tz}` to the existing plan route, `tz` being
   * the zone shown, and stays disabled while the
   * POST runs; a failure shows `errorLines` inline (a 400 is the CLI's
   * message). Success names the created plan's id. Dismiss hides the card.
   * #12800: a routine check also shows its account and labels and that it has
   * no tools, and Create posts its `check`; `ta` may still refuse it.
   * A schedule that did not parse or was refused shows its note only.
   * Test: `src/App.test.js` ("schedule card").
   */
  import { onMount } from 'svelte';
  import { createApi, errorLines } from './lib/api.js';
  import { CHECK_ONLY, DRAFTS_ONLY, browserZone, describeCheck, describeRule, findElsewhere, findScheduled, mentionsMessages, scheduledStatus } from './lib/scheduleBlock.js';

  let { api = createApi(), instance, schedule, zone = browserZone() } = $props();

  let dismissed = $state(false);
  let creating = $state(false);
  let created = $state('');
  let createError = $state(null);
  // 'checking' until the plan list is read; then 'ready', 'exists' or 'unchecked'.
  let check = $state('checking');
  let existing = $state('');
  let elsewhere = $state(''); // #14325: an equal plan in another zone; Create stays
  let checkError = $state(null);

  const plan = $derived(schedule.ok ? schedule.plan : null);
  const tz = $derived(plan?.tz ?? zone); // #14325: shown and posted alike

  onMount(async () => {
    if (!schedule.ok) return;
    try {
      const answer = await api.plans(instance);
      const found = findScheduled(answer?.plans, schedule.plan, tz);
      if (found) {
        existing = scheduledStatus(found);
        check = 'exists';
      } else {
        const other = findElsewhere(answer?.plans, schedule.plan, tz);
        if (other) elsewhere = scheduledStatus(other, true);
        check = 'ready';
      }
    } catch (err) {
      checkError = errorLines(err);
      check = 'unchecked';
    }
  });

  async function create() {
    if (!plan || check !== 'ready' || creating || created) return;
    const body = { instruction: plan.instruction, rule: plan.rule, tz };
    if (plan.title) body.title = plan.title;
    if (plan.check) body.check = plan.check;
    creating = true;
    createError = null;
    try {
      const answer = await api.createPlan(instance, body);
      created = String(answer?.plan?.id ?? 'unknown');
    } catch (err) {
      createError = errorLines(err);
    } finally {
      creating = false;
    }
  }
</script>

{#if !schedule.ok}
  <p class="sched-note text-xs text-muted" role="note" data-testid="schedule-note">{schedule.reason}</p>
{:else if !dismissed}
  <div class="sched card" role="group" aria-label={plan.check ? 'Proposed routine check' : 'Proposed scheduled task'} data-testid="schedule-card">
    <div class="sched-body">
      <p class="sched-label text-mono text-xs text-muted">{plan.check ? 'Proposed routine check' : 'Proposed scheduled task'}{plan.title ? ` · ${plan.title}` : ''}</p>
      <p class="sched-instruction" data-testid="schedule-instruction">{plan.instruction}</p>
      <p class="sched-when" data-testid="schedule-when">{describeRule(plan.rule)}</p>
      <p class="text-xs text-muted" data-testid="schedule-zone">Times are in {tz}</p>
      {#if plan.check}
        <p class="sched-when" data-testid="schedule-check">{describeCheck(plan.check)}</p>
        <p class="sched-drafts text-xs" data-testid="schedule-check-only">{CHECK_ONLY}</p>
      {:else if mentionsMessages(plan.instruction)}
        <p class="sched-drafts text-xs" data-testid="schedule-drafts">{DRAFTS_ONLY}</p>
      {/if}
      {#if elsewhere}
        <p class="sched-done text-sm" role="status" data-testid="schedule-elsewhere">{elsewhere}</p>
      {/if}
      {#if created}
        <p class="sched-done text-sm" role="status" data-testid="schedule-created">Scheduled task created: {created}</p>
      {:else if check === 'exists'}
        <p class="sched-done text-sm" role="status" data-testid="schedule-exists">{existing}</p>
      {:else}
        {#if check === 'unchecked'}
          <div class="sched-error text-sm" role="alert" data-testid="schedule-check-error">
            <p>Could not check the existing scheduled tasks, so Create is off:</p>
            {#each checkError as line}<p>{line}</p>{/each}
          </div>
        {/if}
        {#if createError}
          <div class="sched-error text-sm" role="alert" data-testid="schedule-error">
            {#each createError as line}<p>{line}</p>{/each}
          </div>
        {/if}
        <div class="sched-actions">
          <button
            class="btn btn-primary btn-sm"
            type="button"
            data-testid="schedule-create"
            disabled={creating || check !== 'ready'}
            onclick={create}
          >
            {creating ? 'Creating…' : check === 'checking' ? 'Checking…' : 'Create'}
          </button>
          <button class="btn btn-sm" type="button" data-testid="schedule-dismiss" disabled={creating} onclick={() => (dismissed = true)}>Dismiss</button>
        </div>
      {/if}
    </div>
  </div>
{/if}

<style>
  .sched {
    margin-top: var(--trusty-space-3);
    border-left: 3px solid var(--trusty-accent);
  }
  .sched-body {
    padding: var(--trusty-space-3);
  }
  .sched-body p {
    margin: 0 0 var(--trusty-space-2);
    overflow-wrap: anywhere;
  }
  .sched-instruction {
    white-space: pre-wrap;
  }
  .sched-when {
    font-weight: 600;
  }
  .sched-drafts {
    color: var(--trusty-warning);
  }
  .sched-error {
    margin-bottom: var(--trusty-space-2);
    padding: var(--trusty-space-2) var(--trusty-space-3);
    border-left: 3px solid var(--trusty-danger);
    background: var(--trusty-danger-soft);
  }
  .sched-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--trusty-space-2);
  }
  .sched-note {
    margin: var(--trusty-space-2) 0 0;
    font-style: italic;
  }
  /* A phone: the buttons fill the card's width. */
  @media (max-width: 720px) {
    .sched-actions .btn {
      flex: 1 1 0;
    }
  }
</style>
