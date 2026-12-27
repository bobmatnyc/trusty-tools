/**
 * Why: the site needs a count of downloads by tool, version and page. GA4's
 * automatic `file_download` carries neither the tool nor the version, and
 * whether it is on is a setting outside this repository.
 *
 * What: `watchDownloads` puts one listener on the document, so a link inside
 * markdown HTML and a page reached by client-side navigation both count. It
 * sends one `tool_download` event per click that makes the browser fetch an
 * eligible file. Eligible is what `describeDownload` accepts:
 *
 *   - a file under this site's `/downloads/`;
 *   - an asset attached to a release of a bobmatnyc repository on GitHub.
 *
 * A release PAGE, an install page and a copied command fetch no file, so they
 * are not downloads. Neither is a checksum or signature: it accompanies one.
 *
 * Duplicates: the event has its own name and its own parameter names.
 * `file_download` is reserved by GA4 and may already be sent for the same
 * click, so reports count `tool_download` and never add the two together. See
 * website/README.md, "Download events".
 *
 * Test: `downloads.test.ts`; `tests/mobile-overflow.test.ts` ("sends one
 * tool_download…") in a real browser against the production build.
 */

import { mayAnalyticsBeSent } from './consent';

export const DOWNLOAD_EVENT = 'tool_download';

/** GA4 cuts an event parameter value at 100 characters. */
const MAX_VALUE = 100;

const RELEASE_ASSET =
	/^\/bobmatnyc\/[^/]+\/releases\/(?:download\/([^/]+)|latest\/download)\/([^/]+)$/;
const SITE_FILE = /^\/downloads\/([^/]+)$/;
const COMPANION = /\.(?:sha256|sha512|sig|asc|minisig)$/i;
const ARCHIVE = /\.(?:tar\.(?:gz|xz|zst|bz2)|tgz|zip|gz|dmg|pkg|deb|rpm|exe|msi|whl)$/i;
/** `aarch64-apple-darwin`, `x86_64-unknown-linux-gnu`, `x86_64-linux-al2023`. */
const PLATFORM = /-((?:aarch64|arm64|x86_64|amd64|universal)-(?:apple|unknown|linux|pc)[\w-]*)$/;
const NAME_VERSION = /^(.+?)-v?(\d+\.\d+\.\d+.*)$/;

export interface Download {
	/** File name alone, never its URL. */
	download_file: string;
	tool?: string;
	version?: string;
	platform?: string;
}

/** The eligible download `href` points at, or `null`. */
export function describeDownload(href: string, siteOrigin: string): Download | null {
	let url: URL;
	try {
		url = new URL(href, siteOrigin);
	} catch {
		return null;
	}

	let file: string | undefined;
	let tag: string | undefined;
	if (url.origin === siteOrigin) {
		file = SITE_FILE.exec(url.pathname)?.[1];
	} else if (url.origin === 'https://github.com') {
		const asset = RELEASE_ASSET.exec(url.pathname);
		tag = asset?.[1];
		file = asset?.[2];
	}
	if (!file || COMPANION.test(file)) return null;

	const stem = file.replace(ARCHIVE, '');
	const platform = PLATFORM.exec(stem)?.[1];
	const rest = platform ? stem.slice(0, -platform.length - 1) : stem;
	// The file name first, then the release tag (`<crate>-v<version>`).
	const named = NAME_VERSION.exec(rest) ?? (tag ? NAME_VERSION.exec(tag) : null);

	return {
		download_file: file,
		...(named ? { tool: named[1], version: named[2] } : {}),
		...(platform ? { platform } : {})
	};
}

/** `url` without its query and fragment, either of which can carry private data. */
function bare(url: string): string {
	try {
		const { origin, pathname } = new URL(url);
		return origin + pathname;
	} catch {
		return '';
	}
}

function send(link: HTMLAnchorElement, download: Download): void {
	const { gtag } = window as Window & { gtag?: (...args: unknown[]) => void };
	if (typeof gtag !== 'function' || !mayAnalyticsBeSent()) return;

	const cta = (link.textContent ?? '').replace(/\s+/g, ' ').trim();
	const fields: Record<string, string> = {};
	for (const [key, value] of Object.entries({ ...download, source_page: location.pathname, cta })) {
		if (value) fields[key] = value.slice(0, MAX_VALUE);
	}

	gtag('event', DOWNLOAD_EVENT, {
		...fields,
		// GA4 adds both to every event with their query strings, unless given here.
		page_location: bare(location.href),
		page_referrer: bare(document.referrer)
	});
}

/** Starts counting on `doc`; returns the function that stops it. */
export function watchDownloads(doc: Document): () => void {
	const onClick = (event: MouseEvent) => {
		// `click` covers the main button with or without modifiers, and Enter on a
		// focused link. `auxclick` covers the middle button and also fires for the
		// right one, which opens a menu and fetches nothing.
		if (event.button !== (event.type === 'auxclick' ? 1 : 0)) return;
		const link = event.target instanceof Element ? event.target.closest('a[href]') : null;
		if (!(link instanceof HTMLAnchorElement)) return;
		const download = describeDownload(link.href, location.origin);
		if (download) send(link, download);
	};

	// Capture, and no `defaultPrevented` check: SvelteKit's router prevents the
	// default on every same-origin link, then loads a non-route itself.
	doc.addEventListener('click', onClick, true);
	doc.addEventListener('auxclick', onClick, true);
	return () => {
		doc.removeEventListener('click', onClick, true);
		doc.removeEventListener('auxclick', onClick, true);
	};
}
