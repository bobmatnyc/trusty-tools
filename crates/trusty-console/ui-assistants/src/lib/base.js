/*
 * Why: #11749 — the console serves this page at `/tools/assistants/` and
 * answers its calls under `/api/console/assistants`. The console injects that
 * prefix as `window.__ASSISTANTS_BASE__` (src/tools_ui.rs), the same
 * arrangement the search, memory, analyze and secrets pages use.
 * What: `listUrl()`, `turnsUrl(id, limit)`, `askUrl(id)`, the #14068 memory
 * URLs (`memoryUrl`, `drawerUrl`) and the #12866 plan URLs (`plansUrl`, `planUrl`, `planActionUrl`) resolve against
 * the injected base, read once at module load. With no injected base they
 * resolve against `/api/console/assistants` on the page's own origin. The
 * list route has no trailing slash, so the base is kept without one.
 * Test: `src/lib/base.test.js`.
 */

const FALLBACK = '/api/console/assistants';

function computeBase() {
  let base = FALLBACK;
  if (typeof window !== 'undefined' && window.__ASSISTANTS_BASE__) {
    base = window.__ASSISTANTS_BASE__;
  } else if (typeof document !== 'undefined') {
    base = new URL(FALLBACK, document.baseURI).href;
  }
  return base.replace(/\/+$/, '');
}

const API_BASE = computeBase();

/** `GET /api/console/assistants`. */
export function listUrl() {
  return API_BASE;
}

/**
 * `GET /api/console/assistants/{id}/turns?limit=N`.
 * @param {string} id
 * @param {number} limit
 */
export function turnsUrl(id, limit) {
  return `${API_BASE}/${encodeURIComponent(id)}/turns?limit=${limit}`;
}

/**
 * `POST /api/console/assistants/{id}/ask`.
 * @param {string} id
 */
export function askUrl(id) {
  return `${API_BASE}/${encodeURIComponent(id)}/ask`;
}

/**
 * `GET /api/console/assistants/{id}/memory` (#14068).
 * @param {string} id
 */
export function memoryUrl(id) {
  return `${API_BASE}/${encodeURIComponent(id)}/memory`;
}

/**
 * `GET /api/console/assistants/{id}/memory/{drawerId}` (#14068).
 * @param {string} id
 * @param {string} drawerId
 */
export function drawerUrl(id, drawerId) {
  return `${memoryUrl(id)}/${encodeURIComponent(drawerId)}`;
}

/**
 * `GET|POST /api/console/assistants/{id}/plans` (#12865).
 * @param {string} id
 */
export function plansUrl(id) {
  return `${API_BASE}/${encodeURIComponent(id)}/plans`;
}

/**
 * `DELETE /api/console/assistants/{id}/plans/{planId}`.
 * @param {string} id
 * @param {string} planId
 */
export function planUrl(id, planId) {
  return `${plansUrl(id)}/${encodeURIComponent(planId)}`;
}

/**
 * `POST /api/console/assistants/{id}/plans/{planId}/{action}`.
 * @param {string} id
 * @param {string} planId
 * @param {'pause' | 'resume' | 'edit'} action
 */
export function planActionUrl(id, planId, action) {
  return `${planUrl(id, planId)}/${action}`;
}
