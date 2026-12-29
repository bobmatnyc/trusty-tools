<script>
  /*
   * Why: #14068 — the owner reads what the selected assistant remembers.
   * What: lists the assistant's drawers and opens one by id, read only. An
   * empty memory, a cut list and a failure are three different notes: a
   * failure shows `errorLines` and no list. An answer whose `state` is not
   * known is a failure too. An answer for an instance or drawer no longer
   * selected is dropped. Every memory string renders as text.
   * Test: `src/Memory.test.js`.
   */
  import { untrack } from 'svelte';
  import { createApi, errorLines } from './lib/api.js';

  let { api = createApi(), instance = '' } = $props();

  const UNREADABLE = "the console's memory answer could not be read";

  let list = $state(null);
  let listError = $state(null);
  let opened = $state('');
  let drawer = $state(null);
  let drawerError = $state(null);
  // Bumped on every list load and every open; an older answer is dropped.
  let listTicket = 0;
  let drawerTicket = 0;

  $effect(() => {
    const id = instance;
    untrack(() => load(id));
  });

  function closeDrawer() {
    drawerTicket += 1;
    opened = '';
    drawer = null;
    drawerError = null;
  }

  async function load(id) {
    listTicket += 1;
    const mine = listTicket;
    list = null;
    listError = null;
    closeDrawer();
    if (id === '') return;
    try {
      const answer = await api.memory(id);
      if (mine !== listTicket) return;
      if (['ok', 'empty', 'truncated'].includes(answer.state) && Array.isArray(answer.drawers)) list = answer;
      else listError = [UNREADABLE];
    } catch (err) {
      if (mine === listTicket) listError = errorLines(err);
    }
  }

  async function open(drawerId) {
    closeDrawer();
    const mine = drawerTicket;
    opened = drawerId;
    try {
      const answer = await api.drawer(instance, drawerId);
      if (mine !== drawerTicket) return;
      if (typeof answer.drawer?.content === 'string') drawer = answer.drawer;
      else drawerError = [UNREADABLE];
    } catch (err) {
      if (mine === drawerTicket) drawerError = errorLines(err);
    }
  }
</script>

{#if instance === ''}
  <p class="empty">Choose an instance.</p>
{:else}
  <section class="card" aria-label="Memory">
    <div class="card-header">
      <span class="text-mono">Memory · {instance}</span>
      <button class="btn btn-sm" data-testid="memory-reload" onclick={() => load(instance)}>Reload</button>
    </div>
    <div class="card-body">
      {#if listError}
        <div class="notice error" role="alert" data-testid="memory-error">
          {#each listError as line}<p>{line}</p>{/each}
        </div>
      {:else if !list}
        <p class="text-muted" data-testid="memory-loading"><span class="spinner"></span> loading memory</p>
      {:else if list.state === 'empty'}
        <p class="empty" data-testid="memory-empty">Nothing is saved in this assistant's memory.</p>
      {:else}
        {#if list.state === 'truncated'}
          <p class="notice warn" data-testid="memory-truncated">
            showing the first {list.drawers.length} drawers; there are more
          </p>
        {/if}
        <ul class="drawers">
          {#each list.drawers as row (row.drawer_id)}
            <li>
              <button
                class="drawer"
                aria-expanded={opened === row.drawer_id}
                data-testid="drawer"
                data-id={row.drawer_id}
                onclick={() => (opened === row.drawer_id ? closeDrawer() : open(row.drawer_id))}
              >
                <span class="text-mono text-xs text-muted">{row.created_at}</span>
                <span class="text" data-testid="drawer-preview">{row.preview}</span>
              </button>
              {#if opened === row.drawer_id}
                {#if drawerError}
                  <div class="notice error" role="alert" data-testid="drawer-error">
                    {#each drawerError as line}<p>{line}</p>{/each}
                  </div>
                {:else if drawer}
                  <div class="notice" data-testid="drawer-open">
                    <p class="text" data-testid="drawer-content">{drawer.content}</p>
                    {#if Array.isArray(drawer.tags) && drawer.tags.length > 0}
                      <p class="text-xs text-muted">{drawer.tags.join(', ')}</p>
                    {/if}
                  </div>
                {:else}
                  <p class="text-muted"><span class="spinner"></span> opening</p>
                {/if}
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </section>
{/if}

<style>
  .drawers {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .drawer {
    display: flex;
    flex-direction: column;
    gap: var(--trusty-space-1);
    width: 100%;
    padding: var(--trusty-space-3) 0;
    border: none;
    border-bottom: 1px solid var(--trusty-border);
    background: transparent;
    color: var(--trusty-text-primary);
    text-align: left;
  }
  .drawer:hover {
    background: var(--trusty-surface-hover);
  }
  .text {
    margin: 0;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .notice {
    margin: var(--trusty-space-2) 0;
    padding: var(--trusty-space-2) var(--trusty-space-3);
    border: 1px solid var(--trusty-border);
    border-left-width: 3px;
    border-radius: var(--trusty-radius-sm);
    font-size: var(--trusty-fs-sm);
  }
  .notice p {
    margin: 0;
  }
  .notice.error {
    border-left-color: var(--trusty-danger);
    background: var(--trusty-danger-soft);
  }
  .notice.warn {
    border-left-color: var(--trusty-warning);
    background: var(--trusty-warning-soft);
  }
</style>
