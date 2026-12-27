import { execFileSync } from 'node:child_process';
import { createServer } from 'node:http';
import { existsSync, readFileSync, rmSync, statSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import type { AddressInfo } from 'node:net';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { chromium, type Browser, type Page } from 'playwright';

import { whatsNewSections } from '../src/lib/changelog/site';

/**
 * Why: `tests/build-smoke.test.ts` proves the production build's HTML
 * contains the right text, but jsdom (the `unit` project's environment) has
 * no layout engine — it cannot compute `scrollWidth`, so it cannot see a page
 * scroll sideways. `/whats-new` did exactly that on the live site (471px of
 * `document.documentElement.scrollWidth` against a 375px viewport, from
 * inline `<code>` identifiers with no space to wrap at), and nothing in this
 * suite would have caught it before a real browser measured it. This file is
 * that measurement: a real Chromium (already cached locally by the
 * `@playwright/test` install under `crates/trusty-agents/ui`, so this adds no
 * new browser download) loads the PRODUCTION build's static output and reads
 * `scrollWidth`/`clientWidth` the same way a phone would.
 * What: serves `.vercel/output/static` from a plain Node HTTP server (the
 * adapter's clean-URL convention — `/whats-new` -> `whats-new.html`,
 * `/docs/x` -> `docs/x.html` — mirrors `routeToArtifact` in
 * `build-smoke.test.ts`) and asserts, at 320px and 375px, that no page's
 * `<html>` scrolls horizontally. 320px is deliberately narrower than the
 * 375px the defect was measured at, so a fix tuned to exactly one width
 * cannot pass by luck.
 *
 * TWO assertions per route/width, not one, and the second exists because the
 * first is not enough: `app.css` gives `main` an `overflow: clip` backstop
 * (see its comment — a residue from ~225 inline `<code>` spans' layout
 * rounding, not any one element; `clip` rather than `hidden` specifically so
 * `main` never becomes a `position: sticky` scroll-container boundary — see
 * that comment for the docs-sidebar breakage `hidden` caused and the desktop
 * test below that catches it). The backstop clips overflow at `main`'s own
 * boundary, so `document.documentElement.scrollWidth` reads clean even when
 * something overflows `main` and renders cut off and unreadable — confirmed
 * empirically: a long unbroken run of plain prose (no `<code>` wrapper, so
 * none of `.doc-prose :not(pre) > code`'s own containment applies) injected
 * into a changelog item left `document.documentElement.scrollWidth` at
 * exactly `clientWidth` while `main.scrollWidth` read 1697 against a 375
 * `clientWidth`, and the text was visibly sliced off mid-run in a
 * screenshot. The document-level assertion alone is decorative against that
 * failure mode — it would stay green while a future changelog entry
 * rendered clipped. `main.scrollWidth <= main.clientWidth` measures INSIDE
 * the clipping boundary, so it still catches that case; the document-level
 * assertion stays because it is what would catch overflow OUTSIDE `main`
 * (the sticky header, the footer).
 *
 * Known limitation, left as a limitation rather than solved speculatively
 * (code-critic MEDIUM on #5254): these two assertions cover overflow
 * escaping `document` and overflow escaping `main`. A THIRD element clipping
 * overflow somewhere between `main` and the content — none exists in this
 * codebase today — could in principle contain something that overflows IT
 * while both current checks stay green, the same way `main` alone
 * previously hid content from the document-level check. No such ancestor
 * exists to test against, so no synthetic one is added here; a future
 * intermediate clipping container would need its own scrollWidth-vs-
 * clientWidth measurement, following this same pattern.
 *
 * `MAIN_TOLERANCE_PX` exists because turning that measurement on surfaced a
 * second, pre-existing thing at 320px: `/whats-new` sits 1px over even on
 * the clean build, and it is cosmetic — the exhaustive per-element audit run
 * while fixing this (every `<code>`/text-node bounding rect, by hand) found
 * nothing rendered past the viewport edge; it took removing whole sections
 * of content to move the number, the signature of sub-pixel rounding
 * accumulated across the ~225 code spans on that page, not a real spatial
 * overflow. 1px is kept as an explicit, narrow allowance for exactly that —
 * not "a wider hidden" — and stays two orders of magnitude below anything a
 * real clipped-content regression produces (the injection proof below reads
 * main.scrollWidth 1697 against a 375 clientWidth).
 *
 * The homepage's own card-grid overflow (#5255) is fixed rather than tolerated,
 * so `/` is now asserted at both widths. Its cards carried no `min-w-0`, and a
 * grid item's automatic minimum size is its content's min-content width — the
 * what's-new strip's changelog prose measured 367px, widening the card to 417px
 * inside a 343px column. That read main.scrollWidth 433 against a 375
 * clientWidth; with `min-w-0` on the card both widths land exactly on their
 * clientWidth. Nothing about it was specific to 320px, and the earlier reading
 * of "37px at 320px only" was taken while this file's `beforeAll` was timing
 * out at 60s and skipping every measurement in it (#5200).
 * Test: this file.
 */

const HERE = path.dirname(fileURLToPath(import.meta.url));
const WEBSITE_ROOT = path.resolve(HERE, '..');
const OUTPUT = path.join(WEBSITE_ROOT, '.vercel/output');
const STATIC = path.join(OUTPUT, 'static');

/** Sub-pixel layout rounding, not a real overflow — see the file doc above. */
const MAIN_TOLERANCE_PX = 1;

// `/tools/trusty-search` is the plain-prose flagship and stays as the control.
// `/claude-mpm-migration` (#6268) carries four tables of inline `<code>`
// identifiers and two `<pre>` blocks — the two shapes that actually scroll a
// page sideways — and, like `/install` below, does not go through
// `ToolPage.svelte`, so it inherits none of that component's already-measured
// containment. It is also the page that pushed the nav to four links, which is
// the header's own wrap case at 320px.
// `/install` (#5110) carries more `<pre>` blocks than any other page here —
// every audience's commands are in the document at once, hidden panels
// included — and a `<pre>` never wraps, so it is the strongest case for the
// containment rule this file measures. It does not go through
// `ToolPage.svelte` either.
const ROUTES = [
	'/whats-new',
	'/',
	'/docs',
	'/docs/getting-started/install',
	'/tools/trusty-search',
	'/claude-mpm-migration',
	'/install'
];
const WIDTHS = [375, 320];

/** No whitespace, and none of the HTML-entity-risky characters (`<`, `>`, `&`,
 * `"`) that would make `item.html`'s escaped form differ from the browser's
 * unescaped `textContent` — see `longestInlineCodeIdentifier` below. */
const SAFE_UNESCAPED_IDENTIFIER = /^[\w./:-]+$/;

/**
 * Why: pinning one specific identifier (`pipeline::citation_check::…`) broke
 * the moment its release aged out of `/whats-new`'s `DETAILED_RELEASES`
 * window (#5461) — trusty-review shipped past 0.11.0, and at the time CI ran
 * this suite nowhere (#5200), so the drift was silent. `whatsNewSections()` is
 * the exact data `/whats-new` renders from, so picking a probe out of it can
 * never target content the page has stopped showing.
 * What: the longest whitespace-free `<code>` run across every flagship
 * crate's currently-detailed releases — standing in for "a long inline
 * identifier", whichever one happens to be current.
 * Test: this file (`keeps a long inline identifier on /whats-new intact`).
 */
function longestInlineCodeIdentifier(): string {
	const { crates } = whatsNewSections();
	let longest = '';
	for (const crate of crates) {
		for (const release of crate.detailed) {
			for (const category of release.categories) {
				for (const item of category.items) {
					for (const match of item.html.matchAll(/<code>([^<]+)<\/code>/g)) {
						const candidate = match[1];
						if (candidate.length > longest.length && SAFE_UNESCAPED_IDENTIFIER.test(candidate)) {
							longest = candidate;
						}
					}
				}
			}
		}
	}
	return longest;
}

/** `/whats-new` -> `whats-new.html`; `/` -> `index.html`; `/a/b` -> `a/b.html`. */
function routeToFile(route: string): string {
	if (route === '/') return 'index.html';
	return `${route.slice(1)}.html`;
}

const CONTENT_TYPES: Record<string, string> = {
	'.html': 'text/html',
	'.css': 'text/css',
	'.js': 'text/javascript',
	'.woff2': 'font/woff2',
	'.svg': 'image/svg+xml',
	'.json': 'application/json'
};

/**
 * Why: a route that only maps clean URLs to their HTML file (the adapter's
 * own convention) serves a page with every CSS/JS subresource 404ing — the
 * page then renders in the browser's UA stylesheet, not Foundry's, which
 * changes `scrollWidth` by hundreds of pixels and has nothing to do with the
 * defect this file measures. Static assets under `_app/`, `fonts/`, etc. are
 * served from their literal path FIRST; only an extension-less request falls
 * back to the clean-URL HTML mapping.
 */
function resolveStaticFile(url: string): string | null {
	const clean = url.split('?')[0];
	const literal = path.join(STATIC, clean);
	if (existsSync(literal) && statSync(literal).isFile()) return literal;
	const mapped = path.join(STATIC, routeToFile(clean));
	if (existsSync(mapped)) return mapped;
	return null;
}

let server: ReturnType<typeof createServer>;
let baseUrl: string;
let browser: Browser;

beforeAll(async () => {
	// Independent of `build-smoke.test.ts`'s own build — Vitest gives each
	// test file no ordering guarantee, so this can't assume that file's
	// `beforeAll` already ran, or that `.vercel/output` is still the build it
	// left behind. Cleared for the same reason build-smoke.test.ts clears it:
	// `adapter-vercel` symlinks a function's `node_modules` on generation and
	// errors EEXIST re-running into a directory that already has one. Both
	// smoke files building the SAME fixed `.vercel/output` path is also why
	// `vite.config.ts` sets `fileParallelism: false` on this project — two
	// concurrent builds would race on this same rmSync/build sequence instead
	// of just re-running it safely in turn.
	rmSync(OUTPUT, { recursive: true, force: true });

	// Same production-mode build build-smoke.test.ts uses, for the same
	// reason: `vite build` alone reads `NODE_ENV` from the Vitest process,
	// which is `test`, not `production`.
	execFileSync('node', [path.join(WEBSITE_ROOT, 'node_modules/vite/bin/vite.js'), 'build'], {
		cwd: WEBSITE_ROOT,
		stdio: 'inherit',
		env: { ...process.env, NODE_ENV: 'production' }
	});

	server = createServer((req, res) => {
		const file = resolveStaticFile(req.url ?? '/');
		if (!file) {
			res.writeHead(404);
			res.end('not found');
			return;
		}
		const contentType = CONTENT_TYPES[path.extname(file)] ?? 'application/octet-stream';
		res.writeHead(200, { 'content-type': contentType });
		res.end(readFileSync(file));
	});
	await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
	const { port } = server.address() as AddressInfo;
	baseUrl = `http://127.0.0.1:${port}`;
	browser = await chromium.launch();
	// #5200: no per-hook override — this hook runs a real `vite build` (1m21s
	// measured), so the project's own `hookTimeout: 300_000` governs.
});

afterAll(async () => {
	await browser?.close();
	await new Promise<void>((resolve) => server.close(() => resolve()));
});

describe('no page scrolls horizontally on mobile', () => {
	for (const width of WIDTHS) {
		for (const route of ROUTES) {
			it(`${route} at ${width}px`, async () => {
				const page = await browser.newPage({ viewport: { width, height: 800 } });
				try {
					await page.goto(baseUrl + route, { waitUntil: 'networkidle' });
					const measurements = await page.evaluate(() => {
						const main = document.querySelector('main');
						return {
							doc: {
								scrollWidth: document.documentElement.scrollWidth,
								clientWidth: document.documentElement.clientWidth
							},
							// `main` clips overflow-x itself (app.css), so ITS OWN
							// scrollWidth vs clientWidth is what still catches content
							// that overflows main and renders clipped — the document
							// pair alone cannot (see the file-level comment above).
							main: main ? { scrollWidth: main.scrollWidth, clientWidth: main.clientWidth } : null
						};
					});
					expect(
						measurements.doc.scrollWidth,
						`${route} at ${width}px: document scrollWidth ${measurements.doc.scrollWidth} > clientWidth ${measurements.doc.clientWidth}`
					).toBeLessThanOrEqual(measurements.doc.clientWidth);
					if (measurements.main) {
						expect(
							measurements.main.scrollWidth,
							`${route} at ${width}px: <main> scrollWidth ${measurements.main.scrollWidth} > clientWidth ${measurements.main.clientWidth} (tolerance ${MAIN_TOLERANCE_PX}px) — content overflows main and renders clipped`
						).toBeLessThanOrEqual(measurements.main.clientWidth + MAIN_TOLERANCE_PX);
					}
				} finally {
					await page.close();
				}
			});
		}
	}

	// The regression this suite exists for: a long, space-free inline
	// identifier stays on one line and legible rather than breaking
	// mid-character — `.doc-prose :not(pre) > code` in `app.css` scrolls the
	// SPAN instead of wrapping it arbitrarily. The identifier itself is
	// derived from the live changelog data below, never pinned — see
	// `longestInlineCodeIdentifier`.
	it('keeps a long inline identifier on /whats-new intact, not broken mid-character', async () => {
		const identifier = longestInlineCodeIdentifier();
		expect(
			identifier.length,
			'no long inline <code> identifier found across any flagship’s currently-detailed releases — this probe needs different content to target'
		).toBeGreaterThan(20);

		const page = await browser.newPage({ viewport: { width: 375, height: 800 } });
		try {
			await page.goto(baseUrl + '/whats-new', { waitUntil: 'networkidle' });
			const text = await page.evaluate((needle) => {
				const code = Array.from(document.querySelectorAll('code')).find((c) =>
					c.textContent?.includes(needle)
				);
				return code?.textContent ?? null;
			}, identifier);
			expect(text).toContain(identifier);
		} finally {
			await page.close();
		}
	});

	// The regression the mobile-only matrix above cannot see: the `/docs`
	// sidebar (`routes/docs/+layout.svelte`) is `hidden` below `lg`, so a
	// 320/375px viewport never renders it — the desktop-only breakage
	// `overflow-x: hidden` caused on `main` (code-critic HIGH on #5254) is
	// invisible to every case above by construction. `overflow: clip` on
	// `main` does not create a scroll container the way `hidden` did, so
	// `position: sticky` inside `main` keeps computing against the viewport
	// instead of `main` itself. Proved this both ways, the same way the
	// `main`-vs-`document` measurement above was proved: reverting `app.css`
	// to `overflow-x: hidden` and re-running this test fails —
	// `sidebarTop after scroll: -667` — before failing it back to `clip`.
	it('keeps the /docs sidebar sticky at desktop width', async () => {
		const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
		try {
			await page.goto(baseUrl + '/docs/getting-started/install', { waitUntil: 'networkidle' });
			const before = await page.evaluate(() => {
				const nav = document.querySelector('nav[aria-label="Documentation"].sticky');
				return nav?.getBoundingClientRect().top ?? null;
			});
			expect(
				before,
				'sidebar nav not found before scroll — is it still `lg:block`?'
			).not.toBeNull();

			await page.evaluate(() => window.scrollTo(0, 800));
			await page.waitForTimeout(100);
			const after = await page.evaluate(
				() =>
					document.querySelector('nav[aria-label="Documentation"].sticky')?.getBoundingClientRect()
						.top
			);
			expect(
				after,
				`sidebar top drifted from ${before} to ${after} after scrolling — main became a scroll container`
			).toBe(before);
		} finally {
			await page.close();
		}
	});
});

/**
 * #12729: at 820px (an iPad) the nav wrapped to a second row and the sticky
 * header took a third of the screen. Phone, tablet and desktop widths each
 * keep the wordmark, the nav (inline from 768px, the menu below it) and the
 * theme toggle on one row: every visible row item overlaps one horizontal band,
 * no inline nav link is clipped, and the header stays one row tall.
 */
const HEADER_WIDTHS = [320, 390, 767, 768, 820, 1024, 1280];
/** One row: py-3 (24px) plus the tallest item (the 28px wordmark line) plus the border. */
const HEADER_MAX_HEIGHT_PX = 64;

describe('the site header stays one row', () => {
	for (const width of HEADER_WIDTHS) {
		it(`at ${width}px`, async () => {
			const page = await browser.newPage({ viewport: { width, height: 900 } });
			try {
				await page.goto(baseUrl + '/docs', { waitUntil: 'networkidle' });
				const header = await page.evaluate(() => {
					const visible = (el: Element | null) =>
						!!el && getComputedStyle(el).display !== 'none' && el.getClientRects().length > 0;
					const head = document.querySelector('body header')!;
					const nav = head.querySelector('nav[aria-label="Main"]:not(details nav)');
					const menu = head.querySelector('details');
					const items = [
						head.querySelector('a[href="/"]'),
						...(visible(nav) ? [...nav!.querySelectorAll('a')] : []),
						visible(menu) ? menu!.querySelector('summary') : null,
						head.querySelector('[role="radiogroup"]')
					].filter((el): el is Element => el !== null);
					const rects = items.map((el) => el.getBoundingClientRect());
					return {
						height: head.getBoundingClientRect().height,
						inlineNav: visible(nav),
						menu: visible(menu),
						links: visible(nav) ? nav!.querySelectorAll('a').length : 0,
						maxTop: Math.max(...rects.map((r) => r.top)),
						minBottom: Math.min(...rects.map((r) => r.bottom)),
						navOverflow: nav ? nav.scrollWidth - nav.clientWidth : 0,
						docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth
					};
				});
				const label = `${width}px: ${JSON.stringify(header)}`;
				expect(header.inlineNav, label).toBe(width >= 768);
				expect(header.menu, label).toBe(width < 768);
				if (header.inlineNav) expect(header.links, label).toBe(7);
				expect(header.maxTop, `${label} — an item sits on a second row`).toBeLessThan(
					header.minBottom
				);
				expect(header.height, label).toBeLessThanOrEqual(HEADER_MAX_HEIGHT_PX);
				expect(header.navOverflow, `${label} — the inline nav clips a link`).toBeLessThanOrEqual(0);
				expect(header.docOverflow, label).toBeLessThanOrEqual(0);
			} finally {
				await page.close();
			}
		});
	}

	it('opens the phone menu with every nav link', async () => {
		const page = await browser.newPage({ viewport: { width: 390, height: 900 } });
		try {
			await page.goto(baseUrl + '/', { waitUntil: 'networkidle' });
			await page.click('header details summary');
			const links = await page.$$eval('header details nav a', (anchors) =>
				anchors.filter((a) => a.getBoundingClientRect().width > 0).map((a) => a.textContent?.trim())
			);
			expect(links).toEqual([
				'Home',
				'Docs',
				'Learn',
				'Roadmap',
				"What's new",
				'From claude-mpm',
				'GitHub'
			]);
		} finally {
			await page.close();
		}
	});
});

/**
 * Flexible home columns: the home section groups (Coming, Features, How-tos, Guides)
 * sat in two fixed ~500px columns, leaving the right of a wide window empty
 * and a third group alone on a second row. They now flex-wrap with a 18rem
 * basis: as many as fit share a row, each grows to fill it, and the row
 * reaches the content edge. 18rem plus the 2.5rem gap gives 3 across in the
 * 68rem content column, 2 at tablet widths and 1 at phone widths.
 */
const GROUP_WIDTHS = [
	{ width: 390, perRow: 1 },
	{ width: 1280, perRow: 3 },
	{ width: 1920, perRow: 3 }
];
/** Sub-pixel rounding allowance for edge comparisons. */
const EDGE_TOLERANCE_PX = 1;

describe('the home section groups use flexible columns', () => {
	for (const { width, perRow } of GROUP_WIDTHS) {
		it(`at ${width}px: ${perRow} across, filling the row, no overflow`, async () => {
			const page = await browser.newPage({ viewport: { width, height: 900 } });
			try {
				await page.goto(baseUrl + '/', { waitUntil: 'networkidle' });
				const m = await page.evaluate(() => {
					const lists = [...document.querySelectorAll('#articles ul')];
					const groups = lists.map((ul) => ul.parentElement!);
					const rects = groups.map((g) => g.getBoundingClientRect());
					const box = groups[0]?.parentElement;
					const bounds = box?.getBoundingClientRect();
					return {
						ids: groups.map((g) => g.querySelector('h2')?.id),
						rows: rects.map((r) => Math.round(r.top)),
						lefts: rects.map((r) => Math.round(r.left)),
						rights: rects.map((r) => r.right),
						boxRight: bounds?.right ?? 0,
						boxLeft: bounds?.left ?? 0,
						docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth
					};
				});
				const label = `${width}px: ${JSON.stringify(m)}`;
				expect(m.ids.length, `${label} — need at least 2 groups to measure`).toBeGreaterThan(1);
				expect(m.docOverflow, label).toBeLessThanOrEqual(0);

				// Groups on the first row, in document order.
				const firstRowTop = m.rows[0];
				const firstRow = m.rows.filter((top) => Math.abs(top - firstRowTop) <= 1).length;
				expect(firstRow, `${label} — groups on the first row`).toBe(Math.min(perRow, m.ids.length));

				// Every row reaches the content edge: no empty band on the right.
				for (const top of new Set(m.rows)) {
					const edge = Math.max(...m.rights.filter((_, i) => m.rows[i] === top));
					expect(
						Math.abs(edge - m.boxRight),
						`${label} — row at ${top} stops short of the content edge`
					).toBeLessThanOrEqual(EDGE_TOLERANCE_PX);
				}
			} finally {
				await page.close();
			}
		});
	}
});

/**
 * #14150: `@vercel/analytics/sveltekit` subscribed to `$app/stores`, which
 * SvelteKit 3 replaced with a stub that throws `app_stores_removed`. The throw
 * ran during hydration, so every page logged a pageerror and the client app
 * never started: the theme toggle did nothing and links did full page loads.
 * The checks below load the production build in a real browser and need the
 * client app running: no pageerror on any page kind, the toggle switches the
 * theme, a nav link navigates without a document reload, and each navigation
 * queues a Vercel pageview.
 */
const RUNTIME_ROUTES = [
	'/',
	'/articles/the-architect',
	'/tools/trusty-search',
	'/docs',
	'/docs/getting-started/install',
	'/whats-new'
];

type QueuedCall = [string, { path?: string; route?: string }?];

describe('the client app runs on the production build', () => {
	for (const route of RUNTIME_ROUTES) {
		it(`${route} raises no page error`, async () => {
			const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
			const errors: string[] = [];
			page.on('pageerror', (error) => errors.push(error.message));
			try {
				await page.goto(baseUrl + route, { waitUntil: 'networkidle' });
				expect(errors, `${route}: ${errors.join(' | ')}`).toEqual([]);
			} finally {
				await page.close();
			}
		});
	}

	it('switches the theme from the header toggle', async () => {
		const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
		try {
			await page.goto(baseUrl + '/', { waitUntil: 'networkidle' });
			const isDark = () => page.evaluate(() => document.documentElement.classList.contains('dark'));
			await page.click('header [role="radio"][aria-label="Dark theme"]');
			expect(await isDark()).toBe(true);
			await page.click('header [role="radio"][aria-label="Light theme"]');
			expect(await isDark()).toBe(false);
		} finally {
			await page.close();
		}
	});

	it('navigates client-side and queues a pageview for each navigation', async () => {
		const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
		try {
			await page.goto(baseUrl + '/', { waitUntil: 'networkidle' });
			// A full page load discards this marker; a client-side navigation keeps it.
			await page.evaluate(() => ((window as unknown as { __noReload: boolean }).__noReload = true));
			await page.click('header nav[aria-label="Main"]:not(details nav) a[href="/docs"]');
			await page.waitForURL(baseUrl + '/docs');
			await page.waitForLoadState('networkidle');
			const state = await page.evaluate(() => {
				const w = window as unknown as { __noReload?: boolean; vaq?: unknown[] };
				return { noReload: w.__noReload === true, queue: (w.vaq ?? []) as QueuedCall[] };
			});
			expect(state.noReload, 'clicking /docs reloaded the document').toBe(true);
			// The beacon script 404s on this local server, so every call stays in
			// `window.vaq`, the queue `@vercel/analytics` fills before it loads.
			const paths = state.queue.filter(([kind]) => kind === 'pageview').map(([, e]) => e?.path);
			expect(paths, JSON.stringify(state.queue)).toEqual(['/', '/docs']);
		} finally {
			await page.close();
		}
	});
});

/**
 * Why: `src/lib/analytics/downloads.test.ts` has no router and no built page.
 * Here SvelteKit prevents the default on the ZIP link and loads the file
 * itself, and the link sits in rendered markdown.
 * What: the Google hosts are blocked, so every `gtag` call stays in
 * `window.dataLayer`, and the `tool_download` calls are read from there.
 */
const PLUGIN_ARTICLE = '/articles/using-chatgpt-with-the-architect';
const PLUGIN_LINK = 'a[href="/downloads/architect-communication-0.1.0.zip"]';

async function openWithoutGoogle(refuse: boolean): Promise<Page> {
	const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
	await page.route(/googletagmanager\.com|google-analytics\.com/, (route) => route.abort());
	if (refuse) {
		await page.addInitScript(() =>
			Object.defineProperty(navigator, 'globalPrivacyControl', { value: true })
		);
	}
	return page;
}

function downloadEvents(page: Page): Promise<Record<string, string>[]> {
	return page.evaluate(() => {
		const { dataLayer } = window as unknown as { dataLayer: ArrayLike<unknown>[] };
		return dataLayer
			.map((call) => Array.from(call))
			.filter(([command, name]) => command === 'event' && name === 'tool_download')
			.map(([, , fields]) => fields as Record<string, string>);
	});
}

describe('download events on the production build', () => {
	it('sends one tool_download per click, by mouse, keyboard and middle button', async () => {
		const page = await openWithoutGoogle(false);
		try {
			await page.goto(`${baseUrl}/?token=SECRET`, { waitUntil: 'networkidle' });
			await page.evaluate(() => ((window as unknown as { __noReload: boolean }).__noReload = true));
			await page.click(`main a[href="${PLUGIN_ARTICLE}"]`);
			await page.waitForURL(baseUrl + PLUGIN_ARTICLE);
			const link = page.locator(PLUGIN_LINK);

			const [file] = await Promise.all([page.waitForEvent('download'), link.click()]);
			expect(file.suggestedFilename()).toBe('architect-communication-0.1.0.zip');
			expect(await downloadEvents(page)).toEqual([
				{
					download_file: 'architect-communication-0.1.0.zip',
					tool: 'architect-communication',
					version: '0.1.0',
					source_page: PLUGIN_ARTICLE,
					cta: 'Download Architect Communication 0.1.0 (ZIP)',
					page_location: baseUrl + PLUGIN_ARTICLE,
					page_referrer: ''
				}
			]);

			await Promise.all([page.waitForEvent('download'), link.press('Enter')]);
			expect(await downloadEvents(page)).toHaveLength(2);
			await link.click({ button: 'middle' });
			await expect.poll(async () => (await downloadEvents(page)).length).toBe(3);

			// A visit to the install page and a copied command add nothing.
			await page.click('header nav[aria-label="Main"]:not(details nav) a[href="/"]');
			await page.waitForURL(`${baseUrl}/`);
			await page.click('main a[href="/install"]');
			await page.waitForURL(`${baseUrl}/install`);
			await page.locator('main button[aria-label^="Copy"]:visible').first().click();
			expect(await downloadEvents(page)).toHaveLength(3);
			const noReload = await page.evaluate(
				() => (window as unknown as { __noReload?: boolean }).__noReload
			);
			expect(noReload, 'the walk was client-side').toBe(true);
		} finally {
			await page.close();
		}
	});

	it('sends no tool_download under Global Privacy Control, and still downloads', async () => {
		const page = await openWithoutGoogle(true);
		try {
			await page.goto(baseUrl + PLUGIN_ARTICLE, { waitUntil: 'networkidle' });
			await Promise.all([page.waitForEvent('download'), page.click(PLUGIN_LINK)]);
			expect(await downloadEvents(page)).toEqual([]);
		} finally {
			await page.close();
		}
	});
});
