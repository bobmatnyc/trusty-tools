<script>
  /*
   * Why: #12800 — the owner sees where a routine check looks and how the last
   * look ended, and changes its interval or labels without losing the plan.
   * What: `plan.check` and `plan.check_state` as `ta plan list --json` prints
   * them. The last result is "nothing new", "N new" or "failed" with its
   * reason; a run the owner stopped by a pause or delete is no failure. Edit
   * opens a form with the interval and the labels; the account is shown and
   * cannot be changed. Save gives `save` only what changed; `ta` judges the
   * values. A check on another rule than `every` keeps it while the interval
   * is blank.
   * Test: `src/Plans.test.js` ("routine check").
   */
  import { describeCheck, runTime } from './lib/scheduleBlock.js';

  let { plan, busy = false, save } = $props();

  /** `ta`'s reason for a run ended by a pause or a delete (`plan/check_tick.rs`). */
  const STOPPED = 'plan deleted or paused after its claim; not posted';

  let editing = $state(false);
  let every = $state(null);
  let unit = $state('minutes');
  let labels = $state('');

  const last = $derived.by(() => {
    const s = plan.check_state;
    const at = runTime(s?.last_checked_at, plan.tz);
    if (!at || !s.last_result) return { failed: false, text: 'Not checked yet' };
    const left = s.left_out > 0 ? `; ${s.left_out} from lists or promotions left out` : '';
    if (s.last_result === 'nothing_new') return { failed: false, text: `Last check ${at}: nothing new${left}` };
    if (s.last_result === 'reported') return { failed: false, text: `Last check ${at}: ${s.new_items} new${left}` };
    if (s.last_error === STOPPED) return { failed: false, text: `Last check ${at}: stopped` };
    return { failed: true, text: `Last check ${at} failed: ${s.last_error || 'no reason recorded'}` };
  });

  /** What Save sends: the changed fields only, or null while nothing is right to send. */
  const change = $derived.by(() => {
    const body = {};
    const blank = every === null || every === '';
    if (!blank) {
      const n = Number(every);
      if (!Number.isInteger(n) || n < 1) return null;
      const secs = n * (unit === 'hours' ? 3600 : 60);
      if (plan.rule?.kind !== 'every' || plan.rule.secs !== secs) body.rule = { kind: 'every', secs };
    } else if (plan.rule?.kind === 'every') {
      return null;
    }
    const list = labels.split(',').map((l) => l.trim()).filter(Boolean);
    if (list.length === 0) return null;
    if (list.join() !== plan.check.selection.join()) body.selection = list;
    return Object.keys(body).length > 0 ? body : null;
  });

  function open() {
    const secs = plan.rule?.kind === 'every' ? plan.rule.secs : null;
    unit = secs !== null && secs % 3600 === 0 ? 'hours' : 'minutes';
    every = secs === null ? null : secs / (unit === 'hours' ? 3600 : 60);
    labels = plan.check.selection.join(', ');
    editing = true;
  }

  async function submit(event) {
    event.preventDefault();
    if (!change || busy) return;
    if (await save(change)) editing = false; // a refused edit keeps what was typed
  }
</script>

<div class="text-xs" data-testid="plan-check">{describeCheck(plan.check)}</div>
<div class="text-xs last" class:failed={last.failed} data-testid="plan-check-last">{last.text}</div>
{#if editing}
  <form class="edit" onsubmit={submit} data-testid="plan-edit-form">
    <p class="text-xs text-muted">Account {plan.check.account}. It cannot be changed; for another account add a new check.</p>
    <label class="form-label">Every
      <input class="input narrow" type="number" min="1" step="1" data-testid="plan-edit-every" bind:value={every} />
    </label>
    <label class="form-label">Unit
      <select class="input" data-testid="plan-edit-unit" bind:value={unit}>
        <option value="minutes">minutes</option>
        <option value="hours">hours</option>
      </select>
    </label>
    <label class="form-label">Labels, separated by commas
      <input class="input" data-testid="plan-edit-labels" bind:value={labels} />
    </label>
    <button class="btn btn-sm btn-primary" type="submit" data-testid="plan-edit-save" disabled={busy || !change}>Save</button>
    <button class="btn btn-sm btn-ghost" type="button" data-testid="plan-edit-cancel" onclick={() => (editing = false)}>Cancel</button>
  </form>
{:else if plan.state === 'active' || plan.state === 'paused'}
  <button class="btn btn-sm" type="button" data-testid="plan-edit" disabled={busy} onclick={open}>Edit</button>
{/if}

<style>
  .last {
    overflow-wrap: anywhere;
  }
  .last.failed {
    color: var(--trusty-danger);
    font-weight: 600;
  }
  .edit {
    display: flex;
    flex-wrap: wrap;
    align-items: end;
    gap: var(--trusty-space-2);
  }
  .edit p {
    flex-basis: 100%;
    margin: 0;
  }
  .narrow {
    width: 6em;
  }
</style>
