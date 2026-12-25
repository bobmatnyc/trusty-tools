/*
 * Why: #13112 slice 4 — the owner asks an assistant to schedule something and
 * the answer proposes the task in one fenced ```schedule JSON block. The page
 * turns that block into a confirm card; nothing is created without a click.
 * What: `scheduleAllowed(turn)` is the fail-closed exclusion: no card on a
 * scheduled run (`origin` other than `owner` when the turn carries the field)
 * or on a plan thread (`thread_key` starting `plan_`). `parseSchedule(text)`
 * finds the ```schedule fences in an answer: `null` for none, else
 * `{ ok: true, plan }` with `plan = { instruction, rule, title?, tz? }` in the
 * shape of the console's create body (`plans_cli.rs` `CreateBody`), or
 * `{ ok: false, refused, reason }` for a block that does not parse or
 * validate (`refused` is true for a multi-day request and for a zone that
 * cannot be used; #14325). `tz` is there only when the block names a zone;
 * without it the card uses the browser's. `stripSchedule(text)`
 * is the answer as printed, with every ```schedule fence removed (#13175).
 * `describeRule` says
 * the rule in plain words; `mentionsMessages` says whether the instruction
 * touches mail or messages to other people. `findScheduled(plans, plan, zone)`
 * finds a plan in any state but deleted with the same instruction, an equal
 * rule (`sameRule`) and the zone the card shows, so a reloaded card never
 * makes a second plan; `findElsewhere` finds one that differs only in its
 * zone. `scheduledStatus` says what that plan is ("Already scheduled", "Ran
 * on <time>"). #12800: a block may carry `check`, a look for new items before
 * each run; `describeCheck` says it in plain words, and `sameCheck` keeps a
 * check and a plain task, or two accounts, from being taken for one plan.
 * Test: `src/lib/scheduleBlock.test.js`, `src/App.test.js` ("schedule card").
 */

const FENCE_OPEN = /^ {0,3}```[ \t]*schedule[ \t]*\r?$/;
const FENCE_CLOSE = /^ {0,3}```[ \t]*\r?$/;
const AT_TIME = /^([01]\d|2[0-3]):([0-5]\d)$/;
const AT_DATE_TIME = /^(\d{4})-(\d{2})-(\d{2})T([01]\d|2[0-3]):([0-5]\d)$/;
const MAX_INSTRUCTION = 2000;
const MAX_TITLE = 200;

const DAYS = [
  ['mon', 'Monday'],
  ['tue', 'Tuesday'],
  ['wed', 'Wednesday'],
  ['thu', 'Thursday'],
  ['fri', 'Friday'],
  ['sat', 'Saturday'],
  ['sun', 'Sunday'],
];
const DAY_NAME = new Map(DAYS.flatMap(([short, full]) => [[short, full], [full.toLowerCase(), full]]));

/** Keys each rule kind takes besides `kind`, as `plans_cli.rs` `RuleBody` does. */
const RULE_KEYS = {
  once: ['at'],
  every: ['secs'],
  hourly: [],
  daily: ['at'],
  weekly: ['weekday', 'at'],
  monthly: ['day', 'at'],
};

/** What a block that does not parse or validate shows. */
export const NOT_UNDERSTOOD = 'Schedule not understood; no task was proposed.';

/** What a multi-day request shows: `weekly` takes one weekday. */
export const MULTI_DAY = 'Several days a week cannot be scheduled yet: a weekly task runs on one weekday. Ask for one day, or a daily task.';

/** What a block naming an unknown zone, or a fixed offset, shows; the zone is never replaced (#14325). */
export const zoneRefused = (tz) =>
  `The time zone "${tz.slice(0, 64)}" cannot be used, so no task was proposed. Ask again with a zone name such as UTC or America/New_York.`;

/** What a card adds when the instruction touches mail or messages. */
export const DRAFTS_ONLY = 'Drafts only, never sends';

/** What the card of a routine check adds (#12800); a check's turn has no tools (`ask/check_turn.rs`). */
export const CHECK_ONLY = 'Sees only the sender, subject and first words of new messages. It has no tools: it cannot send, mark or delete anything.';

const own = (o, k) => Object.prototype.hasOwnProperty.call(o, k);
const isObject = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);

/**
 * Whether an answer on `turn` may carry a schedule card. Fails closed.
 * @param {Record<string, unknown>} turn
 */
export function scheduleAllowed(turn) {
  if (!isObject(turn)) return false;
  // See #13112: a turn that names its origin must name the owner; absent means an owner ask.
  if (own(turn, 'origin') && turn.origin !== 'owner') return false;
  if (own(turn, 'thread_key')) {
    const key = turn.thread_key;
    if (key !== null && key !== undefined && typeof key !== 'string') return false;
    if (typeof key === 'string' && key.startsWith('plan_')) return false;
  }
  return true;
}

/** The bodies of every closed ```schedule fence in `text`. */
function scheduleFences(text) {
  const lines = String(text).split('\n');
  const out = [];
  for (let i = 0; i < lines.length; i += 1) {
    if (!FENCE_OPEN.test(lines[i])) continue;
    let end = -1;
    for (let j = i + 1; j < lines.length; j += 1) {
      if (FENCE_CLOSE.test(lines[j])) {
        end = j;
        break;
      }
    }
    // An unclosed fence still counts, so it shows the not-understood note.
    out.push(end < 0 ? null : lines.slice(i + 1, end).join('\n'));
    if (end < 0) break;
    i = end;
  }
  return out;
}

/** The weekday names an instruction mentions, deduplicated. */
function weekdaysIn(text) {
  const found = new Set();
  for (const [, full] of DAYS) {
    if (new RegExp(`\\b${full}s?\\b`, 'i').test(text)) found.add(full);
  }
  return found;
}

/** Whether the block asks for more than one day a week. */
function multiDay(block) {
  const rule = block.rule;
  if (isObject(rule)) {
    if (Array.isArray(rule.weekday) || own(rule, 'weekdays') || own(rule, 'days')) return true;
    if (typeof rule.kind === 'string' && /^(weekdays|weekends?|workdays?)$/i.test(rule.kind)) return true;
    if (typeof rule.weekday === 'string' && (/[,&/+]|\band\b|-/.test(rule.weekday) || /^(weekdays?|weekends?)$/i.test(rule.weekday.trim()))) return true;
  }
  const words = `${typeof block.instruction === 'string' ? block.instruction : ''}\n${typeof block.title === 'string' ? block.title : ''}`;
  if (/\b(every weekday|weekdays|weekends?|business days?|workdays?|work days)\b/i.test(words)) return true;
  return weekdaysIn(words).size > 1;
}

function validTime(at) {
  return typeof at === 'string' && AT_TIME.test(at);
}

function validDateTime(at) {
  const m = typeof at === 'string' ? AT_DATE_TIME.exec(at) : null;
  if (!m) return false;
  const [y, mo, d] = [Number(m[1]), Number(m[2]), Number(m[3])];
  const date = new Date(Date.UTC(y, mo - 1, d));
  return date.getUTCFullYear() === y && date.getUTCMonth() === mo - 1 && date.getUTCDate() === d;
}

/** The rule in the route's shape, or null when it does not validate. */
function checkRule(rule) {
  if (!isObject(rule) || typeof rule.kind !== 'string' || !own(RULE_KEYS, rule.kind)) return null;
  const keys = RULE_KEYS[rule.kind];
  if (Object.keys(rule).some((k) => k !== 'kind' && !keys.includes(k))) return null;
  if (keys.some((k) => !own(rule, k))) return null;
  switch (rule.kind) {
    case 'once':
      return validDateTime(rule.at) ? { kind: 'once', at: rule.at } : null;
    case 'every':
      return Number.isInteger(rule.secs) && rule.secs >= 60 && rule.secs % 60 === 0 ? { kind: 'every', secs: rule.secs } : null;
    case 'hourly':
      return { kind: 'hourly' };
    case 'daily':
      return validTime(rule.at) ? { kind: 'daily', at: rule.at } : null;
    case 'weekly': {
      const day = typeof rule.weekday === 'string' ? rule.weekday.trim().toLowerCase() : '';
      return DAY_NAME.has(day) && validTime(rule.at) ? { kind: 'weekly', weekday: rule.weekday.trim(), at: rule.at } : null;
    }
    default:
      return Number.isInteger(rule.day) && rule.day >= 1 && rule.day <= 31 && validTime(rule.at)
        ? { kind: 'monthly', day: rule.day, at: rule.at }
        : null;
  }
}

// See #14325: `UTC`, `GMT` or an `Area/City` name. Intl alone also takes offsets and "EST", which `ta` refuses
// or the owner would misread; ta-chat's static/index.html repeats this rule.
const ZONE_NAME = /^(?:UTC|GMT|[A-Z][A-Za-z_]*(?:\/[A-Z][A-Za-z_-]*){1,2})$/;

/** Whether `tz` is a zone name this browser knows. */
function knownZone(tz) {
  if (!ZONE_NAME.test(tz)) return false;
  try {
    return Boolean(new Intl.DateTimeFormat('en-US', { timeZone: tz }));
  } catch {
    return false;
  }
}

/** The check in the route's shape, or null. `ta` decides which source, account and labels pass (#12800). */
function checkSpec(c) {
  if (!isObject(c) || Object.keys(c).some((k) => !['source', 'account', 'selection'].includes(k))) return null;
  const name = (v) => (typeof v === 'string' && !/[\r\n]/.test(v) ? v.trim() : '');
  const labels = own(c, 'selection') ? c.selection : ['INBOX'];
  if (!Array.isArray(labels) || labels.length === 0) return null;
  const spec = { source: name(c.source), account: name(c.account), selection: labels.map(name) };
  return spec.source && spec.account && spec.selection.every(Boolean) ? spec : null;
}

/** Where a check looks, in plain words. */
export function describeCheck(check) {
  const what = check.source === 'email' ? 'new email' : `new items in ${check.source}`;
  return `Looks for ${what} in account ${check.account}, ${check.selection.length === 1 ? 'label' : 'labels'} ${check.selection.join(', ')}`;
}

/** Whether two plans look at the same place; two plans without a check do. */
export function sameCheck(a, b) {
  if (!isObject(a) || !isObject(b)) return !isObject(a) && !isObject(b);
  const labels = (c) => JSON.stringify([...new Set(Array.isArray(c.selection) ? c.selection : [])].sort());
  return a.source === b.source && a.account === b.account && labels(a) === labels(b);
}

const notUnderstood = () => ({ ok: false, refused: false, reason: NOT_UNDERSTOOD });

/**
 * The schedule an answer proposes.
 * @param {unknown} text  the final answer text of one turn
 * @returns {null | {ok: true, plan: {instruction: string, rule: object, title?: string, tz?: string, check?: object}} | {ok: false, refused: boolean, reason: string}}
 */
export function parseSchedule(text) {
  if (typeof text !== 'string') return null;
  const fences = scheduleFences(text);
  if (fences.length === 0) return null;
  // One block per answer; two or an unclosed one is not understood.
  if (fences.length > 1 || fences[0] === null) return notUnderstood();
  let block;
  try {
    block = JSON.parse(fences[0]);
  } catch {
    return notUnderstood();
  }
  if (!isObject(block)) return notUnderstood();
  if (multiDay(block)) return { ok: false, refused: true, reason: MULTI_DAY };
  if (Object.keys(block).some((k) => !['instruction', 'rule', 'title', 'tz', 'check'].includes(k))) return notUnderstood();
  const instruction = typeof block.instruction === 'string' ? block.instruction.trim() : '';
  if (instruction === '' || instruction.length > MAX_INSTRUCTION) return notUnderstood();
  const rule = checkRule(block.rule);
  if (!rule) return notUnderstood();
  const plan = { instruction, rule };
  if (own(block, 'title') && block.title !== null) {
    if (typeof block.title !== 'string' || block.title.length > MAX_TITLE || /[\r\n]/.test(block.title)) return notUnderstood();
    if (block.title.trim() !== '') plan.title = block.title.trim();
  }
  // #14325: a zone the block names is kept or refused, never replaced by the browser's.
  if (own(block, 'tz')) {
    const tz = typeof block.tz === 'string' ? block.tz.trim() : '';
    if (tz === '') return notUnderstood();
    if (!knownZone(tz)) return { ok: false, refused: true, reason: zoneRefused(tz) };
    plan.tz = tz;
  }
  // #12800: a check that is not understood is refused; without it the same block would be a task with tools.
  if (own(block, 'check')) {
    plan.check = checkSpec(block.check);
    if (!plan.check) return notUnderstood();
  }
  return { ok: true, plan };
}

/**
 * The answer as the page prints it: every ```schedule fence removed, from
 * its open line through its close line, and an unclosed one to the end.
 * Trailing blank lines left by a cut go too; text with no fence comes back
 * unchanged. Applies whether or not the turn may carry a card.
 * @param {unknown} text  the final answer text of one turn
 */
// #13175: the card stands for the block; the raw JSON never shows.
export function stripSchedule(text) {
  const s = String(text ?? '');
  const lines = s.split('\n');
  const kept = [];
  let cut = false;
  for (let i = 0; i < lines.length; i += 1) {
    if (!FENCE_OPEN.test(lines[i])) {
      kept.push(lines[i]);
      continue;
    }
    cut = true;
    let end = lines.length - 1;
    for (let j = i + 1; j < lines.length; j += 1) {
      if (FENCE_CLOSE.test(lines[j])) {
        end = j;
        break;
      }
    }
    i = end;
  }
  if (!cut) return s;
  while (kept.length > 0 && kept[kept.length - 1].trim() === '') kept.pop();
  return kept.join('\n');
}

const ORDINAL = (n) => {
  const tens = n % 100;
  if (tens >= 11 && tens <= 13) return `${n}th`;
  return `${n}${{ 1: 'st', 2: 'nd', 3: 'rd' }[n % 10] ?? 'th'}`;
};

/** The rule in plain words, in the zone the card names. */
export function describeRule(rule) {
  switch (rule.kind) {
    case 'once':
      return `Once, on ${rule.at.slice(0, 10)} at ${rule.at.slice(11)}`;
    case 'every': {
      if (rule.secs % 3600 === 0) {
        const h = rule.secs / 3600;
        return h === 1 ? 'Every hour' : `Every ${h} hours`;
      }
      const m = rule.secs / 60;
      return m === 1 ? 'Every minute' : `Every ${m} minutes`;
    }
    case 'hourly':
      return 'Every hour, on the hour';
    case 'daily':
      return `Every day at ${rule.at}`;
    case 'weekly':
      return `Every ${DAY_NAME.get(rule.weekday.toLowerCase())} at ${rule.at}`;
    default:
      return `On the ${ORDINAL(rule.day)} of every month at ${rule.at}`;
  }
}

/** Whether the instruction touches mail or messages to other people. */
export function mentionsMessages(instruction) {
  return MESSAGES_RE.test(String(instruction));
}

// See #13112: ta-chat's static/index.html repeats this list; change both together.
// A reply counts only as "reply to <someone>" and a post only when it names where
// it goes ("post ... to|in|on"), so "reply with the word OK" is no message.
const MESSAGES_RE = new RegExp(
  '\\b(e-?mails?|e-?mailing|mail\\w*|messag\\w*|send\\w*|texts?|texting|slack\\w*|' +
    'repl(?:y|ies|ied|ying)\\s+to|forward(?:s|ed|ing)?|notif(?:y|ies|ied|ying|ications?)|dms?|' +
    'post(?:s|ed|ing)?(?:\\s+\\S+){0,4}?\\s+(?:to|in|on)|whatsapp|sms)\\b',
  'i',
);

const dayKey = (d) => String(d).trim().toLowerCase().slice(0, 3);

/** Whether two rules in the route's shape name the same schedule; a weekday compares by its first three letters. */
export function sameRule(a, b) {
  if (!isObject(a) || !isObject(b) || a.kind !== b.kind) return false;
  const keys = RULE_KEYS[a.kind];
  if (!keys) return false;
  return keys.every((k) => (k === 'weekday' ? dayKey(a[k]) === dayKey(b[k]) : a[k] === b[k]));
}

// See #13112: which holding plan the card names when several match; an unknown state ranks last.
const STATE_RANK = ['active', 'paused', 'complete', 'missed'];
const rankOf = (state) => (STATE_RANK.includes(state) ? STATE_RANK.indexOf(state) : STATE_RANK.length);

/** `tz` under the one name this browser gives all its aliases; null when it knows no such zone. */
function canonicalZone(tz) {
  try {
    return typeof tz === 'string' ? new Intl.DateTimeFormat('en-US', { timeZone: tz }).resolvedOptions().timeZone : null;
  } catch {
    return null;
  }
}

/** Whether two names mean one zone (`Etc/UTC` and `UTC`); a plan with no zone matches none. */
function sameZone(a, b) {
  const zone = canonicalZone(a);
  return zone !== null && zone === canonicalZone(b);
}

/** Every plan but a deleted one with `plan`'s instruction, an equal rule and the same check: active first, then paused, complete, missed. */
function heldPlans(plans, plan) {
  if (!Array.isArray(plans)) return [];
  return plans
    .filter(
      (p) => isObject(p) && typeof p.state === 'string' && p.state !== 'deleted' &&
        typeof p.instruction === 'string' && p.instruction.trim() === plan.instruction && sameRule(p.rule, plan.rule) && sameCheck(p.check, plan.check),
    )
    .sort((a, b) => rankOf(a.state) - rankOf(b.state));
}

/**
 * The plan that already holds `plan` in `zone`, the zone the card shows, or null.
 * @param {unknown} plans  the plan list the console's GET route answers
 */
export function findScheduled(plans, plan, zone) {
  return heldPlans(plans, plan).find((p) => sameZone(p.tz, zone)) ?? null;
}

/**
 * For a block that names no zone: an otherwise equal plan held in another zone
 * than `zone`, or null. The card names it beside Create (#14325).
 */
export function findElsewhere(plans, plan, zone) {
  if (plan.tz !== undefined) return null;
  return heldPlans(plans, plan).find((p) => !sameZone(p.tz, zone)) ?? null;
}

/** `iso` as `YYYY-MM-DD HH:MM` in zone `tz`; in UTC, marked so, when the zone is unknown. Null for no time. */
export function runTime(iso, tz) {
  const d = typeof iso === 'string' ? new Date(iso) : null;
  if (!d || Number.isNaN(d.getTime())) return null;
  try {
    const opts = { timeZone: tz, year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' };
    const parts = Object.fromEntries(new Intl.DateTimeFormat('en-US', opts).formatToParts(d).map((x) => [x.type, x.value]));
    return `${parts.year}-${parts.month}-${parts.day} ${parts.hour}:${parts.minute}`;
  } catch {
    return `${d.toISOString().slice(0, 16).replace('T', ' ')} UTC`;
  }
}

/**
 * What the card says of `found`, a plan that already holds the block. With
 * `elsewhere` (a `findElsewhere` hit) it names the plan's zone too (#14325);
 * `ta` records a zone on every plan, so one without is said to have none.
 */
export function scheduledStatus(found, elsewhere = false) {
  const id = `(plan ${String(found.id)})`;
  const tz = typeof found.tz === 'string' ? found.tz.trim().slice(0, 64) : '';
  const where = !elsewhere ? '' : tz ? ` in ${tz}` : ' with no time zone recorded';
  switch (found.state) {
    case 'active':
      return `Already scheduled${where} ${id}`;
    case 'paused':
      return `Already scheduled${where}, paused ${id}`;
    case 'complete': {
      const when = runTime(found.last_slot, typeof found.tz === 'string' ? found.tz : 'UTC');
      return when ? `Ran on ${when}${where} ${id}` : `Already ran${where} ${id}`;
    }
    case 'missed':
      return `Missed its run time${where} ${id}`;
    default:
      return `Already exists${where}, ${String(found.state)} ${id}`;
  }
}

/** The browser's IANA zone; the plan's zone when the block names none. */
export function browserZone() {
  return Intl.DateTimeFormat().resolvedOptions().timeZone;
}
