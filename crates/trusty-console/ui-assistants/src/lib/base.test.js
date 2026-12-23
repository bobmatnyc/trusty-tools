import { describe, expect, test } from 'vitest';
import { askUrl, listUrl, planActionUrl, planUrl, plansUrl, turnsUrl } from './base.js';

describe('assistants URLs', () => {
  test('resolve under /api/console/assistants on the page origin', () => {
    const origin = new URL(document.baseURI).origin;
    expect(new URL(listUrl()).pathname).toBe('/api/console/assistants');
    expect(new URL(listUrl()).origin).toBe(origin);
    const turns = new URL(turnsUrl('izzie', 50));
    expect(turns.pathname).toBe('/api/console/assistants/izzie/turns');
    expect(turns.searchParams.get('limit')).toBe('50');
    expect(new URL(askUrl('izzie')).pathname).toBe('/api/console/assistants/izzie/ask');
  });

  test('encode the instance id as one path segment', () => {
    expect(new URL(askUrl('a/b')).pathname).toBe('/api/console/assistants/a%2Fb/ask');
  });

  // #12866: the plan routes of #12865.
  test('plan URLs resolve under the instance', () => {
    expect(new URL(plansUrl('cto')).pathname).toBe('/api/console/assistants/cto/plans');
    expect(new URL(planUrl('cto', 'a1b2c3d4e5f6')).pathname).toBe('/api/console/assistants/cto/plans/a1b2c3d4e5f6');
    expect(new URL(planActionUrl('cto', 'a1b2c3d4e5f6', 'pause')).pathname).toBe(
      '/api/console/assistants/cto/plans/a1b2c3d4e5f6/pause',
    );
    expect(new URL(planActionUrl('cto', 'a1b2c3d4e5f6', 'resume')).pathname).toBe(
      '/api/console/assistants/cto/plans/a1b2c3d4e5f6/resume',
    );
  });

  test('plan URLs encode the instance and plan ids as one segment each', () => {
    expect(new URL(plansUrl('a/b')).pathname).toBe('/api/console/assistants/a%2Fb/plans');
    expect(new URL(planUrl('a/b', 'p/q')).pathname).toBe('/api/console/assistants/a%2Fb/plans/p%2Fq');
    expect(new URL(planActionUrl('a b', 'p?q', 'pause')).pathname).toBe('/api/console/assistants/a%20b/plans/p%3Fq/pause');
  });
});
