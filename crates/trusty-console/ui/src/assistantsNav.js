/**
 * Services rows that open a separate console page, not an in-app view (#13252).
 *
 * Why: the Trusty Assistants page is its own bundle mounted at
 * `/tools/assistants/` (`tools_ui.rs`), not a tab of this SPA. Its row must
 * leave the home page with a full navigation, the way a palace row reaches
 * `/tools/memory/` (`palaceNav.js`).
 *
 * What: maps a service id to the page it opens. The URL is root-relative, so
 * it resolves against whichever host served the home page — loopback or the
 * tailnet name alike.
 *
 * Test: `assistantsNav.test.js` — run `node --test src/assistantsNav.test.js`
 * from `crates/trusty-console/ui`.
 */

/** The assistants page's mount point in the console. */
export const ASSISTANTS_PAGE_URL = '/tools/assistants/';

/** service id → page URL, for every row that opens a page of its own. */
export const SERVICE_PAGE_MAP = Object.freeze({
  'trusty-assistants': ASSISTANTS_PAGE_URL,
});

/**
 * The page a services row opens, or `null` when the row opens an in-app view.
 *
 * @param {string} serviceId the roster id
 * @returns {string | null} a root-relative URL
 */
export function servicePageUrl(serviceId) {
  return Object.hasOwn(SERVICE_PAGE_MAP, serviceId) ? SERVICE_PAGE_MAP[serviceId] : null;
}
