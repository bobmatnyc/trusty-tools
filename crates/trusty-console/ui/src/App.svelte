<script>
  import { onMount, onDestroy } from 'svelte';
  // #6642: the Overview tab is the whole-machine dashboard followed by ONE
  // services section. The "Installed Services" ServiceCard grid and the
  // dashboard's own rollup table were the two duplicates the owner's ruling
  // removed; `ServicesList` replaces both.
  import MachineStatusPanel from './MachineStatusPanel.svelte';
  import ServicesList from './ServicesList.svelte';
  import MemoryTab from './MemoryTab.svelte';
  import SearchTab from './SearchTab.svelte';
  import AnalyzeTab from './AnalyzeTab.svelte';
  import ReviewTab from './ReviewTab.svelte';
  import SessionsTab from './SessionsTab.svelte';
  import ConfigTab from './ConfigTab.svelte';
  // #6929: the Disk view — projects and worktrees by size and staleness.
  // Display-only (DOC-73 §13); the clear action is #6930.
  import DiskTab from './DiskTab.svelte';
  // #11038: the 14-day compression savings.
  import SavingsTab from './SavingsTab.svelte';
  // #6908: the console's own row opens a details pane for the console itself.
  import ConsoleTab from './ConsoleTab.svelte';
  import ThemeSelector from './ThemeSelector.svelte';
  import BrandLockup from './BrandLockup.svelte';
  // #6519: opt-in idle entry to the screensaver route.
  import {
    IDLE_ENTRY_URL,
    IDLE_EVENTS,
    idleExpiredAt,
    readIdleMinutes,
  } from './screensaver.js';
  // #6642: one EventSource for the whole page — see machineStream.js.
  import { createMachineStream, initialState } from './machineStream.js';
  // #6643: the roster read the screensaver shares.
  import { fetchServices } from './servicesList.js';
  // #6909: the labels the tab bar used to carry, now the breadcrumb's.
  import { viewLabel } from './consoleNav.js';
  import * as nav from './consoleNav.js';
  // #13252: rows that open a separate console page (Trusty Assistants).
  import { SERVICE_PAGE_MAP, servicePageUrl } from './assistantsNav.js';
  // #6908: the console's version and uptime, read from the one `/health` probe.
  import { fetchConsoleHealth } from './consoleVersion.js';
  // #9474: the Architect dashboard link, shown only while one is live here.
  import {
    ARCHITECT_WINDOW_NAME,
    CONSOLE_WINDOW_NAME,
    fetchArchitectDashboard,
  } from './architectLink.js';

  // ── state ────────────────────────────────────────────────────────────────

  let services = $state([]);
  let loading = $state(true);
  let error = $state(null);
  // #6909: which view the panel renders. The tab bar that used to set this is
  // gone — the Services list sets it for a service, the header's Config action
  // sets it for Config, and the breadcrumb sets it back to 'overview'.
  // #11038: `/?view=<id>` opens a view directly.
  let view = $state(nav.viewFromSearch(window.location.search));
  // #6642: the 1 s machine-status window every graph on this page draws from,
  // and the single stream that fills it. Not `$state` — nothing renders it.
  let history = $state(initialState());
  let stream;
  // #6908: the console's own build and uptime, from `/health`. The server is
  // the only thing that knows when the process started, so the figure is
  // re-read rather than counted up in the browser — a page left open through a
  // console restart would otherwise keep counting the uptime of a process that
  // is gone. Ten seconds is finer than the resolution the pane prints below an
  // hour, and `/health` is a two-field constant-time handler.
  let consoleVersion = $state(null);
  let consoleUptimeSecs = $state(null);
  const HEALTH_POLL_MS = 10_000;
  let healthTimer;
  // #9474: the dashboard's URL while it is live on this host, else null. Re-read
  // on a timer so the link appears and disappears as the dashboard starts and
  // stops without a reload.
  let architectHref = $state(null);
  const ARCHITECT_POLL_MS = 30_000;
  let architectTimer;

  // Single source of truth: maps service.id → console tab key. A service absent
  // from this map has no dashboard, so `ServicesList` renders its row inert —
  // there is no separate TABBED_SERVICES literal anywhere in the codebase.
  const SERVICE_TAB_MAP = {
    'trusty-search':  'search',
    'trusty-memory':  'memory',
    'trusty-analyze': 'analyze',
    'trusty-review':  'review',
    'trusty-mpm':     'sessions',
    // #6908: the console now lists itself, so its row opens a pane too.
    'trusty-console': 'console',
  };

  // Derived set `ServicesList` asks whether a row is clickable. Kept in sync
  // automatically — no manual mirroring required.
  // #13252: a row that opens its own page is clickable too.
  const tabbedServices = new Set([
    ...Object.keys(SERVICE_TAB_MAP),
    ...Object.keys(SERVICE_PAGE_MAP),
  ]);

  // ── data fetch ───────────────────────────────────────────────────────────

  // #6642: the roster is fetched once so the list is not blank before the
  // stream connects; `cpu_pct` already rides on it, so the %CPU column is
  // populated on first paint and the graphs fill in as samples arrive.
  onMount(async () => {
    // #9474: name this tab so the Architect dashboard's links reuse it.
    window.name = CONSOLE_WINDOW_NAME;
    armIdleWatch();
    stream = createMachineStream({ onState: (next) => (history = next) });
    stream.start();
    // #9474: not awaited — the link is optional and must never hold up the page.
    loadArchitect();
    architectTimer = setInterval(loadArchitect, ARCHITECT_POLL_MS);
    await loadHealth();
    healthTimer = setInterval(loadHealth, HEALTH_POLL_MS);
    const roster = await fetchServices();
    services = roster.services;
    error = roster.error;
    loading = false;
  });

  /** Re-read `/health`, leaving the last known values in place on a failure. */
  async function loadHealth() {
    const health = await fetchConsoleHealth();
    if (health.version !== null) consoleVersion = health.version;
    if (health.uptimeSecs !== null) consoleUptimeSecs = health.uptimeSecs;
  }

  /** Re-read the Architect dashboard link; a failed read hides it. */
  async function loadArchitect() {
    architectHref = await fetchArchitectDashboard();
  }

  // ── idle entry to the screensaver (#6519) ────────────────────────────────

  /** How often the idle check runs. Minutes-scale threshold, so this is cheap. */
  const IDLE_TICK_MS = 10_000;

  let lastInputMs = Date.now();
  let idleTimer;
  const noteInput = () => (lastInputMs = Date.now());

  /**
   * Watch for idleness, but only when the operator asked for it.
   *
   * Default OFF: `readIdleMinutes()` returns 0 unless
   * `trusty-console-screensaver-idle-minutes` is set in localStorage, and this
   * function then attaches nothing. A console that navigates itself away
   * mid-read is worse than no screensaver, so the feature stays opt-in until it
   * earns a settings UI.
   */
  function armIdleWatch() {
    const minutes = readIdleMinutes();
    if (minutes <= 0) return;
    for (const event of IDLE_EVENTS) {
      window.addEventListener(event, noteInput, { passive: true });
    }
    idleTimer = setInterval(() => {
      if (idleExpiredAt(lastInputMs, Date.now(), minutes)) {
        window.location.assign(IDLE_ENTRY_URL);
      }
    }, IDLE_TICK_MS);
  }

  onDestroy(() => {
    stream?.stop();
    clearInterval(idleTimer);
    clearInterval(healthTimer);
    clearInterval(architectTimer);
    for (const event of IDLE_EVENTS) {
      window.removeEventListener(event, noteInput);
    }
  });

  // ── navigation callback for the Services list ────────────────────────────

  /** Open the view for the given service id (if one exists). */
  function handleViewDetails(serviceId) {
    // #13252: a separate page is a full navigation, root-relative so it
    // stays on whichever host (loopback or tailnet) served this page.
    const pageUrl = servicePageUrl(serviceId);
    if (pageUrl) {
      window.location.assign(pageUrl);
      return;
    }
    const tabKey = SERVICE_TAB_MAP[serviceId];
    if (tabKey) view = tabKey;
  }
</script>

<main>
  <!-- #6909: the Foundry app shell puts a breadcrumb on the left of the topbar
       and its actions on the right (docs/design/UI/design-system-svelte
       lib/Topbar.svelte). This header is that topbar: brand and breadcrumb
       left, Config action and theme control right. No tab strip. -->
  <header>
    <div class="header-left">
      <h1><BrandLockup /></h1>
      {#if view !== 'overview'}
        <nav class="crumbs" aria-label="Breadcrumb">
          <span class="crumb-prefix" aria-hidden="true">//</span>
          <ol>
            <li>
              <button type="button" class="crumb-link" onclick={() => (view = 'overview')}>
                Overview
              </button>
            </li>
            <li aria-current="page">
              <span class="crumb-sep" aria-hidden="true">/</span>{viewLabel(view)}
            </li>
          </ol>
        </nav>
      {/if}
    </div>
    <div class="header-right">
      <!-- #9474: an outbound link, not a view — it opens the Architect
           dashboard in the tab named `architect-dashboard` (a new one only if
           none exists). No rel=noopener/noreferrer: either forces a new context
           and defeats name reuse. The link exists only while one is live here. -->
      {#if architectHref}
        <a
          class="header-action"
          href={architectHref}
          target={ARCHITECT_WINDOW_NAME}
        >
          Architect ↗
        </a>
      {/if}
      <!-- #6909: Config is the one former tab with no Services row, so it keeps
           a single header action rather than a re-created tab strip. -->
      <!-- #6929: the Disk view has no Services row either, so it takes the
           same header action Config does. -->
      <button
        type="button"
        class="header-action"
        class:active={view === 'disk'}
        aria-current={view === 'disk' ? 'page' : undefined}
        onclick={() => (view = 'disk')}
      >
        Disk
      </button>
      <!-- #11038: the Savings view, reached the same way. -->
      <button
        type="button"
        class="header-action"
        class:active={view === 'savings'}
        aria-current={view === 'savings' ? 'page' : undefined}
        onclick={() => (view = 'savings')}
      >
        Savings
      </button>
      <button
        type="button"
        class="header-action"
        class:active={view === 'config'}
        aria-current={view === 'config' ? 'page' : undefined}
        onclick={() => (view = 'config')}
      >
        Config
      </button>
      <ThemeSelector />
    </div>
  </header>

  <!-- View panel -->
  <div class="panel">
    {#if view === 'overview'}
      <!-- The dashboard reads its own endpoint, so it renders whether or not
           the service probe below has answered. -->
      <MachineStatusPanel samples={history.samples} />
      <!-- #6642: the one services section on the page, and since #6909 the
           only navigation to a service view. -->
      <ServicesList
        {services}
        serviceSamples={history.serviceSamples}
        dashboards={tabbedServices}
        onOpen={handleViewDetails}
        {loading}
        {error}
      />
    {:else if view === 'search'}
      <SearchTab />
    {:else if view === 'memory'}
      <MemoryTab />
    {:else if view === 'analyze'}
      <AnalyzeTab />
    {:else if view === 'review'}
      <ReviewTab />
    {:else if view === 'sessions'}
      <SessionsTab />
    {:else if view === 'console'}
      <!-- #6908: the console's own details pane, fed from the same roster and
           the same per-service rings the Services row it opened from draws. -->
      <ConsoleTab
        {services}
        serviceSamples={history.serviceSamples}
        sseClientCount={history.sseClientCount}
        version={consoleVersion}
        uptimeSecs={consoleUptimeSecs}
      />
    {:else if view === 'disk'}
      <DiskTab />
    {:else if view === 'savings'}
      <SavingsTab />
    {:else if view === 'config'}
      <ConfigTab />
    {/if}
  </div>
</main>

<style>
  :global(*, *::before, *::after) {
    box-sizing: border-box;
  }
  :global(body) {
    margin: 0;
    font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif;
    background: var(--trusty-content-bg);
    color: var(--trusty-text-primary);
    min-height: 100vh;
  }
  main {
    max-width: 1100px;
    margin: 0 auto;
    padding: 2rem 1rem;
  }
  /* #7167: pin the header so Services, Sessions, event lists and dashboard
     sections scroll beneath it instead of off the top of the viewport.
     `sticky` (not `fixed`) leaves the header's flow slot intact, so nothing
     reflows on load — it only starts holding its position once the page
     scrolls past main's own top padding. The card surface + border-bottom +
     shadow give it a background distinct from the page, so scrolled content
     reads as visibly underneath rather than blending into it. */
  header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    margin-bottom: 1.5rem;
    position: sticky;
    top: 0;
    z-index: 20;
    background: var(--trusty-card-bg);
    border-bottom: 1.5px solid var(--trusty-border);
    box-shadow: var(--trusty-shadow);
  }
  /* The brand lockup owns its own type scale and color (BrandLockup.svelte);
     the heading exists for document structure only. The previous gradient
     wordmark is gone — the Foundry identity is flat, no gradients
     (docs/design/UI/icons/README.md). */
  h1 {
    margin: 0;
    font-size: inherit;
    font-weight: inherit;
  }
  .header-left {
    min-width: 0;
  }
  .header-right {
    display: flex;
    align-items: center;
    gap: 0.5rem;
  }

  /* Breadcrumb (#6909) — the Foundry topbar's `// crumb`, mono and stamped. */
  .crumbs {
    display: flex;
    align-items: baseline;
    gap: 0.35rem;
    margin-top: 0.4rem;
  }
  .crumbs ol {
    display: flex;
    align-items: baseline;
    gap: 0.35rem;
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .crumb-prefix,
  .crumbs li {
    font-family: var(--trusty-mono);
    font-size: 0.68rem;
    font-weight: 600;
    letter-spacing: 0.1em;
    text-transform: uppercase;
    color: var(--trusty-text-secondary);
  }
  .crumbs li[aria-current='page'] {
    color: var(--trusty-text-primary);
  }
  .crumb-sep {
    margin-right: 0.35rem;
    color: var(--trusty-text-secondary);
  }
  .crumb-link {
    background: none;
    border: none;
    padding: 0;
    font: inherit;
    letter-spacing: inherit;
    text-transform: inherit;
    color: inherit;
    cursor: pointer;
    border-bottom: 1px solid transparent;
    transition: color 0.15s, border-color 0.15s;
  }
  .crumb-link:hover,
  .crumb-link:focus-visible {
    color: var(--trusty-accent);
    border-bottom-color: var(--trusty-accent);
  }

  /* Config entry point (#6909) — a header action, sized to the theme control
     beside it so the two read as one row rather than a leftover tab. */
  .header-action {
    background: none;
    border: 1px solid var(--trusty-border);
    border-radius: 0.4rem;
    color: var(--trusty-text-secondary);
    cursor: pointer;
    font-size: 0.72rem;
    font-weight: 500;
    line-height: 1.4;
    padding: 0.25rem 0.6rem;
    transition: background 0.15s, color 0.15s, border-color 0.15s;
  }
  /* #9474: the Architect link shares the action style; drop the anchor's
     underline so it reads as one of the row. */
  a.header-action {
    text-decoration: none;
  }
  .header-action:hover {
    color: var(--trusty-text-primary);
  }
  .header-action.active {
    border-color: var(--trusty-accent);
    color: var(--trusty-accent);
  }

  /* Panel */
  .panel {
    min-height: 200px;
  }
</style>
