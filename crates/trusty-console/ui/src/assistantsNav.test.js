/**
 * Tests for the Services rows that open a separate page (#13252).
 *
 * Run: `node --test src/assistantsNav.test.js` from `crates/trusty-console/ui`.
 */

import test from 'node:test';
import assert from 'node:assert/strict';

import { ASSISTANTS_PAGE_URL, SERVICE_PAGE_MAP, servicePageUrl } from './assistantsNav.js';

test('the assistants row opens the console-served assistants page', () => {
  assert.equal(servicePageUrl('trusty-assistants'), '/tools/assistants/');
  assert.equal(ASSISTANTS_PAGE_URL, '/tools/assistants/');
});

test('the URL is root-relative, so it works on the tailnet host too', () => {
  for (const url of Object.values(SERVICE_PAGE_MAP)) {
    assert.ok(url.startsWith('/') && !url.startsWith('//'), `${url} must not name a host`);
  }
});

test('a service with an in-app view, or none, opens no page', () => {
  assert.equal(servicePageUrl('trusty-search'), null);
  assert.equal(servicePageUrl('nobody'), null);
  assert.equal(servicePageUrl('toString'), null, 'an inherited key is not a mapping');
});
