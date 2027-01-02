import { describe, expect, test } from 'vitest';
import { AssistantsApiError, BUSY_TEXT, UNREACHABLE_TEXT, createApi, errorLines } from './api.js';
import { fakeConsole, planView } from './fake.js';

describe('createApi', () => {
  test('ask is a same-origin JSON POST carrying the question marked typed', async () => {
    const fake = fakeConsole();
    const answer = await createApi(fake.fetchImpl).ask('izzie', 'what is on fire');
    expect(answer.answer).toBe('answer to what is on fire');
    const [call] = fake.calls;
    expect(call.route).toBe('ask');
    expect(call.method).toBe('POST');
    expect(call.body).toEqual({ question: 'what is on fire', input: 'typed' }); // #14811
    expect(call.init.headers['Content-Type']).toBe('application/json');
    // The default credentials mode only; no cross-origin URL.
    expect(call.init.credentials).toBeUndefined();
    expect(new URL(call.url).origin).toBe(new URL(document.baseURI).origin);
  });

  test('turns is a GET that sends the page read header', async () => {
    const fake = fakeConsole();
    await createApi(fake.fetchImpl).turns('izzie', 50);
    const [call] = fake.calls;
    expect(call).toMatchObject({ route: 'turns', id: 'izzie', method: 'GET' });
    expect(call.init.headers).toEqual({ 'X-TA-Console-Read': '1' });
  });

  test.each([
    ['memory', ['izzie'], '/api/console/assistants/izzie/memory'],
    ['drawer', ['izzie', 'd/1'], '/api/console/assistants/izzie/memory/d%2F1'],
  ])('%s is a GET that sends the page read header', async (name, args, path) => {
    const fake = fakeConsole({ memory: () => [200, {}] });
    await createApi(fake.fetchImpl)[name](...args);
    const [call] = fake.calls;
    expect(new URL(call.url, 'http://console.invalid').pathname).toBe(path);
    expect(call.method).toBe('GET');
    expect(call.init.headers).toEqual({ 'X-TA-Console-Read': '1' });
  });

  test('a non-2xx answer throws with the status and the body strings', async () => {
    const fake = fakeConsole({
      ask: () => [503, { error: 'assistant not running', instance: 'izzie', hint: 'run `ta ask-daemon izzie`' }],
    });
    const err = await createApi(fake.fetchImpl).ask('izzie', 'q').catch((e) => e);
    expect(err).toBeInstanceOf(AssistantsApiError);
    expect(err.status).toBe(503);
    expect(err.hint).toBe('run `ta ask-daemon izzie`');
  });

  test('a failed fetch throws status 0', async () => {
    const fake = fakeConsole({ list: () => [0, {}] });
    const err = await createApi(fake.fetchImpl).list().catch((e) => e);
    expect(err.status).toBe(0);
    expect(errorLines(err)).toEqual([UNREACHABLE_TEXT]);
  });
});

describe('errorLines', () => {
  const cases = [
    [503, { error: 'assistant not running', hint: 'HINT verbatim `x`' }, ['assistant not running', 'HINT verbatim `x`']],
    [429, { error: 'assistants busy', kind: 'busy' }, [BUSY_TEXT]],
    [504, { error: 'the assistant did not answer in time', kind: 'timeout' }, ['the assistant did not answer in time (timeout)']],
    [502, { error: 'the assistant could not answer', kind: 'ask' }, ['the assistant could not answer (ask)']],
    [413, { error: 'a question is at most 16384 bytes' }, ['a question is at most 16384 bytes']],
    [400, { error: 'the question may not be blank' }, ['the question may not be blank']],
    [404, { error: 'unknown assistant instance `x`', available: ['cto', 'izzie'] }, ['unknown assistant instance `x`', 'available: cto, izzie']],
    [500, {}, ['HTTP 500']],
  ];
  test.each(cases)('status %i', (status, body, want) => {
    expect(errorLines(new AssistantsApiError(status, body))).toEqual(want);
  });
});

// #12866: the plan routes of #12865.
describe('plan calls', () => {
  test('plans is a GET of the instance plans and returns the plans array', async () => {
    const fake = fakeConsole();
    const answer = await createApi(fake.fetchImpl).plans('cto');
    expect(answer.plans.map((p) => p.id)).toEqual(['a1b2c3d4e5f6', 'b2c3d4e5f6a1']);
    const [call] = fake.calls;
    expect(call).toMatchObject({ route: 'plans', id: 'cto', method: 'GET' });
    expect(call.init.headers).toEqual({ 'X-TA-Console-Read': '1' });
    expect(call.body).toBeUndefined();
  });

  test('createPlan POSTs exactly the body it is given, as JSON', async () => {
    const fake = fakeConsole();
    const body = { instruction: 'Write the report', tz: 'America/New_York', rule: { kind: 'daily', at: '09:00' } };
    const answer = await createApi(fake.fetchImpl).createPlan('cto', body);
    expect(answer.plan.instruction).toBe('Write the report');
    const [call] = fake.calls;
    expect(call).toMatchObject({ route: 'plan-create', id: 'cto', method: 'POST' });
    expect(call.body).toEqual(body);
    expect(call.init.headers['Content-Type']).toBe('application/json');
  });

  test.each([
    ['deletePlan', 'plan-delete', 'DELETE'],
    ['pausePlan', 'plan-pause', 'POST'],
    ['resumePlan', 'plan-resume', 'POST'],
  ])('%s sends %s with no body', async (method, route, verb) => {
    const fake = fakeConsole();
    const answer = await createApi(fake.fetchImpl)[method]('cto', 'a1b2c3d4e5f6');
    expect(answer.plan.id).toBe('a1b2c3d4e5f6');
    const [call] = fake.calls;
    expect(call).toMatchObject({ route, id: 'cto', pid: 'a1b2c3d4e5f6', method: verb });
    expect(call.init.body).toBeUndefined();
  });

  test('a refused create throws with the CLI message and kind', async () => {
    const fake = fakeConsole({
      'plan-create': () => [400, { error: 'unknown time zone `Mars/Base`', kind: 'refused', instance: 'cto' }],
    });
    const err = await createApi(fake.fetchImpl)
      .createPlan('cto', { instruction: 'x', tz: 'Mars/Base', rule: { kind: 'hourly' } })
      .catch((e) => e);
    expect(err).toBeInstanceOf(AssistantsApiError);
    expect(err.status).toBe(400);
    expect(errorLines(err)).toEqual(['unknown time zone `Mars/Base` (refused)']);
  });

  test('the fake plan answers keep the #12865 fixture shape', () => {
    expect(Object.keys(planView('x')).sort()).toEqual(
      [
        'id', 'assistant', 'title', 'instruction', 'rule', 'tz', 'state', 'created_at', 'next_run',
        'next_run_local', 'cadence', 'last_slot', 'last_state', 'last_thread', 'last_error', 'monitor', 'misses',
      ].sort(),
    );
  });
});
