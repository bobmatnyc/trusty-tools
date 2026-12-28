<script>
  /*
   * Why: #12866 — the Scheduled Tasks view lists, adds, pauses, resumes and
   * deletes the plans of the selected assistant over the #12865 routes. A
   * plan's times are local to its zone, and `ta` refuses a plan with no zone,
   * so the page always sends the browser's IANA zone.
   * What: with no instance it shows a prompt and sends nothing. Otherwise it
   * lists the instance's plans (title, instruction, next run in the plan's
   * zone, cadence, zone, state) and offers Pause on an active plan, Resume on
   * a paused one and a two-step Delete. The form builds one rule: a `once`
   * local date and time, `every` N minutes or hours (sent as whole-minute
   * `secs`), `hourly`, `daily`, `weekly`, `monthly` on day N, or the first of
   * each month (`monthly` day 1). A create or an action reloads the list; a
   * create also clears the form. A failure shows `errorLines` in the page. A
   * #12800: a plan with a check also shows `PlanCheck.svelte`: where it looks,
   * how the last look ended, and Edit for its interval and labels. A
   * list answer for an instance no longer selected is dropped. Every plan
   * string renders as text.
   * Test: `src/Plans.test.js`.
   */
  import { untrack } from 'svelte';
  import PlanCheck from './PlanCheck.svelte';
  import { createApi, errorLines } from './lib/api.js';

  let { api = createApi(), instance = '' } = $props();

  const REPEATS = [
    ['once', 'Once'],
    ['every', 'Every N minutes or hours'],
    ['hourly', 'Hourly, on the hour'],
    ['daily', 'Daily'],
    ['weekly', 'Weekly'],
    ['monthly', 'Monthly, on day N'],
    ['first', 'First of each month'],
  ];
  const WEEKDAYS = [
    ['mon', 'Monday'],
    ['tue', 'Tuesday'],
    ['wed', 'Wednesday'],
    ['thu', 'Thursday'],
    ['fri', 'Friday'],
    ['sat', 'Saturday'],
    ['sun', 'Sunday'],
  ];
  /** Repeats that run at a time of day. */
  const TIMED = new Set(['daily', 'weekly', 'monthly', 'first']);
  const STATE_BADGE = { active: 'badge-success', paused: 'badge-warning', missed: 'badge-danger' };
  const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;

  let plans = $state(null);
  let listError = $state(null);
  let actionError = $state(null);
  let acting = $state('');
  let confirming = $state('');
  let formError = $state(null);
  let creating = $state(false);

  let instruction = $state('');
  let title = $state('');
  let repeat = $state('daily');
  let onceAt = $state('');
  let everyN = $state(15);
  let everyUnit = $state('minutes');
  let at = $state('09:00');
  let weekday = $state('mon');
  let day = $state(1);

  // Bumped on every load; a list answer under an older value is dropped.
  let ticket = 0;
  // The instance the shown list belongs to; a reload of it keeps the rows.
  let shownFor = '';

  /** `HH:MM`, or null; a time input may add seconds. */
  function clock(value) {
    const m = /^(\d{2}:\d{2})(:\d{2})?$/.exec(String(value ?? ''));
    return m ? m[1] : null;
  }

  /** The rule the form describes, or null while it is incomplete. */
  function buildRule() {
    const hm = clock(at);
    switch (repeat) {
      case 'once': {
        const m = /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2})(:\d{2}(\.\d+)?)?$/.exec(onceAt ?? '');
        return m ? { kind: 'once', at: m[1] } : null;
      }
      case 'every': {
        // Whole minutes or hours only: `ta` refuses a sub-minute period.
        const n = Number(everyN);
        if (everyN === null || !Number.isInteger(n) || n < 1) return null;
        return { kind: 'every', secs: n * (everyUnit === 'hours' ? 3600 : 60) };
      }
      case 'hourly':
        return { kind: 'hourly' };
      case 'daily':
        return hm ? { kind: 'daily', at: hm } : null;
      case 'weekly':
        return hm ? { kind: 'weekly', weekday, at: hm } : null;
      case 'monthly': {
        const d = Number(day);
        return hm && day !== null && Number.isInteger(d) && d >= 1 && d <= 31 ? { kind: 'monthly', day: d, at: hm } : null;
      }
      case 'first':
        return hm ? { kind: 'monthly', day: 1, at: hm } : null;
      default:
        return null;
    }
  }

  const rule = $derived(buildRule());
  const canCreate = $derived(instance !== '' && !creating && instruction.trim() !== '' && rule !== null);

  $effect(() => {
    const id = instance;
    untrack(() => {
      actionError = null;
      formError = null;
      confirming = '';
      if (id) {
        load(id);
      } else {
        ticket += 1;
        plans = null;
        listError = null;
        shownFor = '';
      }
    });
  });

  async function load(id) {
    ticket += 1;
    const mine = ticket;
    if (shownFor !== id) plans = null;
    shownFor = id;
    listError = null;
    try {
      const answer = await api.plans(id);
      if (mine !== ticket) return;
      plans = Array.isArray(answer.plans) ? answer.plans : [];
    } catch (err) {
      if (mine !== ticket) return;
      listError = errorLines(err);
    }
  }

  function resetForm() {
    instruction = '';
    title = '';
    repeat = 'daily';
    onceAt = '';
    everyN = 15;
    everyUnit = 'minutes';
    at = '09:00';
    weekday = 'mon';
    day = 1;
  }

  async function create(event) {
    event.preventDefault();
    if (!canCreate) return;
    const id = instance;
    const body = { instruction: instruction.trim(), tz: zone, rule };
    if (title.trim() !== '') body.title = title.trim();
    creating = true;
    formError = null;
    try {
      await api.createPlan(id, body);
      if (instance !== id) return;
      resetForm();
      await load(id);
    } catch (err) {
      if (instance === id) formError = errorLines(err);
    } finally {
      creating = false;
    }
  }

  /** Run `pausePlan`, `resumePlan`, `editPlan` or `deletePlan` on one plan, then reload. */
  async function act(planId, method, body) {
    const id = instance;
    acting = planId;
    confirming = '';
    actionError = null;
    try {
      await api[method](id, planId, body);
      if (instance === id) await load(id);
      return true;
    } catch (err) {
      if (instance === id) actionError = errorLines(err);
      return false;
    } finally {
      acting = '';
    }
  }

  const text = (v) => (v === null || v === undefined || v === '' ? 'none' : String(v));
</script>

{#if !instance}
  <p class="empty" data-testid="plans-pick">Choose an assistant instance to see its scheduled tasks.</p>
{:else}
  <section class="card" aria-label="Scheduled tasks">
    <div class="card-header">
      <span class="text-mono">Scheduled tasks · {instance}</span>
      <span class="text-muted text-xs text-mono">by next run</span>
    </div>
    <div class="card-body">
      {#if actionError}
        <div class="notice error" role="alert" data-testid="plan-action-error">
          {#each actionError as line}<p>{line}</p>{/each}
        </div>
      {/if}
      {#if listError}
        <div class="notice error" role="alert" data-testid="plans-error">
          {#each listError as line}<p>{line}</p>{/each}
        </div>
      {:else if !plans}
        <p class="text-muted" data-testid="plans-loading"><span class="spinner"></span> loading scheduled tasks</p>
      {:else if plans.length === 0}
        <p class="empty" data-testid="no-plans">No scheduled tasks yet. Add one below.</p>
      {:else}
        <div class="scroll">
          <table class="table">
            <thead>
              <tr><th>Task</th><th>Next run</th><th>Cadence</th><th>Zone</th><th>State</th><th></th></tr>
            </thead>
            <tbody>
              {#each plans as plan (plan.id)}
                <tr data-testid="plan" data-id={plan.id}>
                  <td>
                    <div class="title" data-testid="plan-title">{text(plan.title)}</div>
                    <div class="text text-muted text-xs" data-testid="plan-instruction-text">{plan.instruction ?? ''}</div>
                    {#if plan.check}
                      <PlanCheck {plan} busy={acting !== ''} save={(body) => act(plan.id, 'editPlan', body)} />
                    {/if}
                  </td>
                  <td class="text-mono text-xs" data-testid="plan-next">{text(plan.next_run_local)}</td>
                  <td data-testid="plan-cadence">{text(plan.cadence)}</td>
                  <td class="text-mono text-xs" data-testid="plan-tz">{text(plan.tz)}</td>
                  <td><span class="badge {STATE_BADGE[plan.state] ?? 'badge-muted'}" data-testid="plan-state">{text(plan.state)}</span></td>
                  <td class="actions">
                    {#if plan.state === 'active'}
                      <button class="btn btn-sm" data-testid="plan-pause" disabled={acting !== ''} onclick={() => act(plan.id, 'pausePlan')}>Pause</button>
                    {:else if plan.state === 'paused'}
                      <button class="btn btn-sm" data-testid="plan-resume" disabled={acting !== ''} onclick={() => act(plan.id, 'resumePlan')}>Resume</button>
                    {/if}
                    {#if confirming === plan.id}
                      <button class="btn btn-sm btn-danger" data-testid="plan-delete-confirm" disabled={acting !== ''} onclick={() => act(plan.id, 'deletePlan')}>Confirm delete</button>
                      <button class="btn btn-sm btn-ghost" data-testid="plan-delete-cancel" onclick={() => (confirming = '')}>Cancel</button>
                    {:else}
                      <button class="btn btn-sm btn-ghost" data-testid="plan-delete" disabled={acting !== ''} onclick={() => (confirming = plan.id)}>Delete</button>
                    {/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </div>
  </section>

  <section class="card" aria-label="Add a scheduled task">
    <form class="card-body" onsubmit={create} data-testid="plan-form">
      <div class="form-group">
        <label class="form-label" for="plan-instruction">Instruction for {instance}</label>
        <textarea id="plan-instruction" class="textarea" rows="3" data-testid="plan-instruction" placeholder="What should the assistant do?" bind:value={instruction}></textarea>
      </div>
      <div class="form-group">
        <label class="form-label" for="plan-title">Title (optional; defaults to the instruction's first line)</label>
        <input id="plan-title" class="input" data-testid="plan-title-input" bind:value={title} />
      </div>
      <div class="row">
        <div class="form-group">
          <label class="form-label" for="plan-repeat">Repeat</label>
          <select id="plan-repeat" class="input" data-testid="plan-repeat" bind:value={repeat}>
            {#each REPEATS as [value, label] (value)}<option {value}>{label}</option>{/each}
          </select>
        </div>
        {#if repeat === 'once'}
          <div class="form-group">
            <label class="form-label" for="plan-once-at">Date and time</label>
            <input id="plan-once-at" class="input" type="datetime-local" data-testid="plan-once-at" bind:value={onceAt} />
          </div>
        {:else if repeat === 'every'}
          <div class="form-group">
            <label class="form-label" for="plan-every-n">Every</label>
            <input id="plan-every-n" class="input narrow" type="number" min="1" step="1" data-testid="plan-every-n" bind:value={everyN} />
          </div>
          <div class="form-group">
            <label class="form-label" for="plan-every-unit">Unit</label>
            <select id="plan-every-unit" class="input" data-testid="plan-every-unit" bind:value={everyUnit}>
              <option value="minutes">minutes</option>
              <option value="hours">hours</option>
            </select>
          </div>
        {/if}
        {#if repeat === 'weekly'}
          <div class="form-group">
            <label class="form-label" for="plan-weekday">Weekday</label>
            <select id="plan-weekday" class="input" data-testid="plan-weekday" bind:value={weekday}>
              {#each WEEKDAYS as [value, label] (value)}<option {value}>{label}</option>{/each}
            </select>
          </div>
        {:else if repeat === 'monthly'}
          <div class="form-group">
            <label class="form-label" for="plan-day">Day of month</label>
            <input id="plan-day" class="input narrow" type="number" min="1" max="31" step="1" data-testid="plan-day" bind:value={day} />
          </div>
        {/if}
        {#if TIMED.has(repeat)}
          <div class="form-group">
            <label class="form-label" for="plan-at">Time</label>
            <input id="plan-at" class="input" type="time" data-testid="plan-at" bind:value={at} />
          </div>
        {/if}
      </div>
      <p class="text-muted text-xs" data-testid="plan-rule-note">
        {#if repeat === 'first'}Runs on the first of each month at the time above.
        {:else if repeat === 'monthly'}Day 1 is the first of each month; a day past the month's end runs on its last day.
        {:else if repeat === 'every'}Whole minutes or hours, counted from when the task is added.
        {:else if repeat === 'hourly'}Runs at the start of every hour.{/if}
        Times are in {zone}, this browser's time zone.
      </p>
      <div class="flex-between mt-3">
        <span class="text-muted text-xs" aria-live="polite">{#if creating}<span class="spinner"></span> adding{/if}</span>
        <button class="btn btn-primary" type="submit" data-testid="plan-create" disabled={!canCreate}>Add task</button>
      </div>
      {#if formError}
        <div class="notice error mt-3" role="alert" data-testid="plan-form-error">
          {#each formError as line}<p>{line}</p>{/each}
        </div>
      {/if}
    </form>
  </section>
{/if}

<style>
  .scroll {
    overflow-x: auto;
  }
  .title {
    font-weight: 600;
    overflow-wrap: anywhere;
  }
  .text {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .actions {
    white-space: nowrap;
    text-align: right;
  }
  .actions .btn + .btn {
    margin-left: var(--trusty-space-1);
  }
  textarea,
  #plan-title {
    width: 100%;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    gap: var(--trusty-space-3);
  }
  .narrow {
    width: 6em;
  }
  .notice {
    margin: 0 0 var(--trusty-space-3);
    padding: var(--trusty-space-2) var(--trusty-space-3);
    border: 1px solid var(--trusty-border);
    border-left-width: 3px;
    border-radius: var(--trusty-radius-sm);
    font-size: var(--trusty-fs-sm);
  }
  .notice p {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .notice.error {
    border-left-color: var(--trusty-danger);
    background: var(--trusty-danger-soft);
  }
</style>
