/**
 * Why: whether this site may send its own analytics events is an open owner
 * decision. Everything that sends one asks this function, so either answer
 * changes this file only.
 * What: `true` unless the browser signals Global Privacy Control or Do Not
 * Track, the reader's stored choice is "denied", or the choice cannot be read.
 * Opt-in would be `return stored === 'granted'` on the last line. Nothing
 * writes `CONSENT_KEY` yet: the site has no banner. The page tag in `app.html`
 * does not ask this function.
 * Test: `downloads.test.ts`, "consent".
 */

/** localStorage key of the reader's choice: "granted" or "denied". */
export const CONSENT_KEY = 'trusty-analytics-consent';

export function mayAnalyticsBeSent(): boolean {
	const nav = navigator as Navigator & { globalPrivacyControl?: boolean };
	if (nav.globalPrivacyControl === true) return false;
	if (nav.doNotTrack === '1' || nav.doNotTrack === 'yes') return false;

	let stored: string | null;
	try {
		stored = localStorage.getItem(CONSENT_KEY);
	} catch {
		// Blocked storage may hold a "no" this code cannot see.
		return false;
	}
	return stored !== 'denied';
}
