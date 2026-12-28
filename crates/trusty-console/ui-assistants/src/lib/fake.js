/*
 * Test-only: a fake console for the page and client tests (#11749).
 * What: `fakeConsole(overrides)` returns `{ fetchImpl, calls, hold, plans }`.
 * Each call records its route (`list`, `turns`, `ask`, and for #12866
 * `plans`, for #14068 `memory`, `drawer`, and `plan-create`, `plan-delete`, `plan-pause`, `plan-resume`),
 * instance id, plan id, method, URL, init and decoded body. Each route
 * answers from a handler `({ id, pid, body, url }) => [status, json]`,
 * overridable per test. The default plan handlers keep a per-fake store,
 * `plans`, keyed by instance, in the JSON shape of the #12865 routes
 * (`tests/assistants_plans.rs`). `hold(route)` holds the next call of that
 * route until the returned `release()` runs. `scheduleAnswer(block)` builds
 * an answer carrying one ```schedule block (#13112).
 */

export const TURNS = {
  izzie: [
    { at: '2026-11-20T10:00:00Z', question: 'first question', answer: 'first answer' },
    { at: '2026-11-21T10:00:00Z', question: 'second question', answer: 'second answer' },
  ],
  cto: [{ at: '2026-11-22T10:00:00Z', question: 'cto question', answer: 'cto answer' }],
};

function turnsBody(id, extra = {}) {
  const turns = TURNS[id] ?? [];
  return {
    instance: id,
    order: 'oldest_first',
    limit: 50,
    total: turns.length,
    skipped: 0,
    truncated: false,
    turns,
    ...extra,
  };
}

/** A memory list as `ta settings memory list` prints one (#14068). */
export function memoryBody(id, extra = {}) {
  const drawers = ['d1', 'd2'].map((d) => ({
    drawer_id: d,
    preview: `${id} ${d} preview`,
    created_at: '2026-12-01T10:00:00Z',
    drawer_type: 'fact',
    tags: [],
  }));
  return { instance: id, palace: `${id}-palace`, state: 'ok', limit: 200, drawers, ...extra };
}

/**
 * A plan as `ta plan list --json` prints one, the shape of the fixture in
 * `tests/assistants_plans.rs` (synthetic values).
 */
export function planView(id, extra = {}) {
  return {
    id,
    assistant: 'cto',
    title: 'Monthly report',
    instruction: 'Write the monthly report',
    rule: { kind: 'monthly', day: 1, at: '09:00' },
    tz: 'America/New_York',
    state: 'active',
    created_at: '2026-12-01T12:00:00Z',
    next_run: '2027-01-01T14:00:00Z',
    next_run_local: '2027-01-01T09:00:00-05:00',
    cadence: 'monthly on day 1 at 09:00',
    last_slot: null,
    last_state: null,
    last_thread: null,
    last_error: null,
    monitor: false,
    misses: 0,
    ...extra,
  };
}

/** The plans each instance starts with: one active, one paused. */
export function initialPlans() {
  return {
    cto: [
      planView('a1b2c3d4e5f6'),
      planView('b2c3d4e5f6a1', {
        title: 'Weekly check',
        instruction: 'Check the open tickets',
        rule: { kind: 'weekly', weekday: 'mon', at: '08:30' },
        tz: 'Europe/Berlin',
        state: 'paused',
        next_run: null,
        next_run_local: null,
        cadence: 'weekly on Monday at 08:30',
      }),
    ],
    izzie: [],
  };
}

const WEEKDAYS = { mon: 'Monday', tue: 'Tuesday', wed: 'Wednesday', thu: 'Thursday', fri: 'Friday', sat: 'Saturday', sun: 'Sunday' };

/** `Rule::cadence` in `ta` (`plan/rule.rs`). */
function cadenceOf(rule) {
  switch (rule.kind) {
    case 'once':
      return `once at ${rule.at.replace('T', ' ')}`;
    case 'every':
      return rule.secs % 3600 === 0 ? `every ${rule.secs / 3600}h` : `every ${rule.secs / 60}m`;
    case 'hourly':
      return 'hourly at :00';
    case 'daily':
      return `daily at ${rule.at}`;
    case 'weekly':
      return `weekly on ${WEEKDAYS[rule.weekday] ?? rule.weekday} at ${rule.at}`;
    default:
      return `monthly on day ${rule.day} at ${rule.at}`;
  }
}

export function defaultHandlers(plans = initialPlans()) {
  let made = 0;
  const find = (id, pid) => (plans[id] ?? []).find((p) => p.id === pid);
  const missing = (id, pid) => [404, { error: `assistant \`${id}\` has no plan \`${pid}\``, instance: id }];
  return {
    list: () => [200, { instances: [{ id: 'cto' }, { id: 'izzie' }] }],
    turns: ({ id }) => [200, turnsBody(id)],
    ask: ({ id, body }) => [200, { instance: id, answer: `answer to ${body.question}` }],
    memory: ({ id }) => [200, memoryBody(id)],
    drawer: ({ id, pid }) => [
      200,
      { instance: id, palace: `${id}-palace`, drawer: { drawer_id: pid, content: `full text of ${pid}`, tags: ['food'] } },
    ],
    plans: ({ id }) => [200, { plans: plans[id] ?? [] }],
    'plan-create': ({ id, body }) => {
      made += 1;
      const plan = planView(`new${made}`, {
        assistant: id,
        title: body.title ?? body.instruction.split('\n')[0].trim(),
        instruction: body.instruction,
        rule: body.rule,
        tz: body.tz,
        cadence: cadenceOf(body.rule),
        check: body.check ?? null,
        next_run_local: '2027-02-01T09:00:00+00:00',
      });
      (plans[id] ??= []).push(plan);
      return [201, { plan }];
    },
    'plan-edit': ({ id, pid, body }) => {
      const plan = find(id, pid);
      if (!plan) return missing(id, pid);
      if (body.rule) Object.assign(plan, { rule: body.rule, cadence: cadenceOf(body.rule) });
      if (body.selection) plan.check.selection = body.selection;
      return [200, { plan }];
    },
    'plan-delete': ({ id, pid }) => {
      const plan = find(id, pid);
      if (!plan) return missing(id, pid);
      plans[id] = plans[id].filter((p) => p.id !== pid);
      return [200, { plan: { ...plan, state: 'deleted' } }];
    },
    'plan-pause': ({ id, pid }) => {
      const plan = find(id, pid);
      if (!plan) return missing(id, pid);
      Object.assign(plan, { state: 'paused', next_run: null, next_run_local: null });
      return [200, { plan }];
    },
    'plan-resume': ({ id, pid }) => {
      const plan = find(id, pid);
      if (!plan) return missing(id, pid);
      Object.assign(plan, { state: 'active', next_run: '2027-01-05T07:30:00Z', next_run_local: '2027-01-05T08:30:00+01:00' });
      return [200, { plan }];
    },
  };
}

export { turnsBody };

/**
 * #13112 slice 4: an answer that proposes a scheduled task, its block written
 * as the assistant is told to write it (`ask/prompt.rs` `SCHEDULE_BLOCK`).
 * `block` is the JSON value, or a string placed in the fence as is.
 */
export function scheduleAnswer(block, lead = 'I can set that up. Confirm it below.') {
  const body = typeof block === 'string' ? block : JSON.stringify(block, null, 2);
  return `${lead}\n\n\`\`\`schedule\n${body}\n\`\`\``;
}

/** A valid block: a daily mail summary (synthetic). */
export const DAILY_BLOCK = {
  instruction: 'Summarize my unread email',
  rule: { kind: 'daily', at: '08:00' },
  title: 'Morning mail',
};

const ROUTE = /^\/api\/console\/assistants(?:\/([^/]+)\/(turns|ask|plans|memory)(?:\/([^/]+)(?:\/(pause|resume|edit))?)?)?$/;

function route(url, method) {
  const path = new URL(url, 'http://console.invalid').pathname;
  const m = path.match(ROUTE);
  // `turns` and `ask` take no sub-path.
  if (!m || (m[3] !== undefined && !['plans', 'memory'].includes(m[2]))) return { name: 'unknown', id: undefined };
  const id = m[1] === undefined ? undefined : decodeURIComponent(m[1]);
  const pid = m[3] === undefined ? undefined : decodeURIComponent(m[3]);
  let name = m[2] ?? 'list';
  if (name === 'memory' && pid !== undefined) name = 'drawer';
  if (name === 'plans') {
    if (m[4]) name = method === 'POST' ? `plan-${m[4]}` : 'unknown';
    else if (pid !== undefined) name = method === 'DELETE' ? 'plan-delete' : 'unknown';
    else if (method === 'POST') name = 'plan-create';
    else if (method !== 'GET') name = 'unknown';
  }
  return { name, id, pid };
}

export function fakeConsole(overrides = {}) {
  const plans = initialPlans();
  const handlers = { ...defaultHandlers(plans), ...overrides };
  const calls = [];
  const holds = {};

  async function fetchImpl(url, init = {}) {
    const { name, id, pid } = route(url, init.method);
    const body = init.body ? JSON.parse(init.body) : undefined;
    calls.push({ route: name, id, pid, url, method: init.method, init, body });
    const held = holds[name]?.shift();
    if (held) await held;
    const handler = handlers[name];
    const [status, json] = handler ? handler({ id, pid, body, url }) : [404, { error: 'no route' }];
    if (status === 0) throw new TypeError('network down');
    return {
      ok: status >= 200 && status < 300,
      status,
      json: async () => json,
    };
  }

  /** Hold the next `name` call until `release()`. */
  function hold(name) {
    let release;
    const gate = new Promise((resolve) => {
      release = resolve;
    });
    (holds[name] ??= []).push(gate);
    return release;
  }

  return { fetchImpl, calls, hold, plans };
}
