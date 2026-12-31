import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, readdirSync, rmSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { beforeAll, describe, expect, it } from 'vitest';
import { installCommand, TOOLS } from '../src/lib/tools';
import { FLAGSHIPS, MPM_DEFINITION_HREF, RELEASED_FLAGSHIPS, SITE_URL } from '../src/lib/site';
import { describeDownload } from '../src/lib/analytics/downloads';
import { AUDIENCES } from '../src/lib/install/audiences';
import { DELIVERY_ORDER } from '../src/lib/articles/articles';
import { parseArticleMeta, splitFrontMatter } from '../src/lib/articles/frontmatter';

/**
 * Why: every other test here reads source files. None of them prove the site
 * actually BUILDS, and a Vercel deploy failure is the expensive way to find
 * that out. This runs the real production build once and asserts the artefacts
 * a Vercel deploy depends on — the Build Output API layout, the prerendered
 * landing page, and the self-hosted fonts.
 * What: shells out to `vite build`, then inspects `.vercel/output/`. Slow
 * (tens of seconds), which is why it lives in its own `smoke` Vitest project
 * with a long timeout rather than alongside the unit tests.
 * Test: this file.
 */

const HERE = path.dirname(fileURLToPath(import.meta.url));
const WEBSITE_ROOT = path.resolve(HERE, '..');
const REPO_ROOT = path.resolve(WEBSITE_ROOT, '..');
const OUTPUT = path.join(WEBSITE_ROOT, '.vercel/output');
const STATIC = path.join(OUTPUT, 'static');

let landingPage = '';

/** Every `/docs/...` route the manifest declares, `/` included. */
function manifestRoutes(): string[] {
	return readFileSync(path.join(REPO_ROOT, 'docs/public-manifest.tsv'), 'utf8')
		.split('\n')
		.filter((line) => line.startsWith('PAGE\t'))
		.map((line) => line.split('\t')[3]);
}

/** `/` → `docs.html`, `/a/b` → `docs/a/b.html`. */
function routeToArtifact(route: string): string {
	return route === '/' ? 'docs.html' : `docs${route}.html`;
}

/** The Build Output API v3 config the adapter emitted. */
function vercelConfig(): { overrides: Record<string, { path: string }>; routes: unknown[] } {
	return JSON.parse(readFileSync(path.join(OUTPUT, 'config.json'), 'utf8'));
}

/**
 * The hand-authored `/tools/<slug>` pages, as emitted static files.
 *
 * `docPages()` below is manifest-driven, so it cannot see these — they are
 * routes, not documentation. Without this the self-containment assertion
 * would silently skip every flagship page.
 */
function toolPages(): string[] {
	return TOOLS.map((tool) => `tools/${tool.slug}.html`);
}

/**
 * The claude-mpm migration page (#6268).
 *
 * It is a route with no `TOOLS` record, so `toolPages()` cannot see it and
 * every assertion driven by that list skips it silently.
 */
const MIGRATION_PAGE = 'claude-mpm-migration.html';
const MIGRATION_ROUTE = '/claude-mpm-migration';

/**
 * The eight-audience install walkthrough (#5110).
 *
 * Like the one above, it is a route with no `TOOLS` record. Its panels are
 * rendered into the prerendered HTML and hidden with the `hidden` attribute
 * rather than mounted on selection, so every audience's commands are in this
 * artifact whether or not JavaScript ever runs — which is what makes asserting
 * them here worth anything.
 */
const INSTALL_PAGE = 'install.html';
const INSTALL_ROUTE = '/install';

/** One audience's panel, sliced out of the built page by its anchor id. */
function installPanel(html: string, id: string): string {
	const start = html.indexOf(`id="panel-${id}"`);
	if (start < 0) return '';
	const next = html.indexOf('id="panel-', start + 1);
	return html.slice(start, next < 0 ? undefined : next);
}

/** Prerendered doc artifacts on disk, as paths relative to the static root. */
function docPages(): Set<string> {
	const found = new Set<string>();
	if (existsSync(path.join(STATIC, 'docs.html'))) found.add('docs.html');
	const walk = (dir: string, prefix: string) => {
		if (!existsSync(dir)) return;
		for (const entry of readdirSync(dir, { withFileTypes: true })) {
			const next = `${prefix}/${entry.name}`;
			if (entry.isDirectory()) walk(path.join(dir, entry.name), next);
			else if (entry.name.endsWith('.html')) found.add(next.slice(1));
		}
	};
	walk(path.join(STATIC, 'docs'), '/docs');
	return found;
}

/**
 * Text a reader would actually see, with markup removed. Tags collapse to
 * NOTHING rather than a space, so `` `a`b `` in markdown and
 * `<code>a</code>b` in HTML normalise to the same string.
 */
function visibleText(html: string): string {
	return html
		.replace(/<script[\s\S]*?<\/script>/g, ' ')
		.replace(/<[^>]+>/g, '')
		.replace(/&#(\d+);/g, (_, code) => String.fromCharCode(Number(code)))
		.replace(/&#x([0-9a-f]+);/gi, (_, code) => String.fromCharCode(parseInt(code, 16)))
		.replace(/&quot;/g, '"')
		.replace(/&lt;/g, '<')
		.replace(/&gt;/g, '>')
		.replace(/&amp;/g, '&')
		.replace(/\s+/g, ' ');
}

/**
 * Why: asserting that `/whats-new` merely renders would pass on an empty
 * frame, which is the exact failure the changelog gate exists to prevent. The
 * expected strings are therefore re-derived from the crate's `CHANGELOG.md`
 * here, by an independent reader — not imported from `$lib/changelog`, which
 * would only prove the parser agrees with itself.
 * What: the newest release's version, and the opening words of its first item.
 */
function newestRelease(crate: string): { version: string; phrase: string } {
	const lines = readFileSync(path.join(REPO_ROOT, 'crates', crate, 'CHANGELOG.md'), 'utf8').split(
		'\n'
	);

	const releaseAt = lines.findIndex((line) => line.startsWith('## ['));
	const version = /^## \[([^\]]+)\]/.exec(lines[releaseAt])![1];

	const categoryAt = lines.findIndex((line, i) => i > releaseAt && line.startsWith('### '));
	const bulletAt = lines.findIndex((line, i) => i > categoryAt && line.startsWith('- '));
	// First LINE of the bullet only: a phrase spanning the wrap would not match
	// the rendered HTML, where the newline is preserved inside the text node.
	const phrase = lines[bulletAt]
		.replace(/^- /, '')
		.replace(/[*`]/g, '')
		.split(/\s+/)
		.slice(0, 5)
		.join(' ');

	return { version, phrase };
}

/** Every built client-side JS chunk, concatenated. */
function clientBundle(): string {
	const chunks: string[] = [];
	const walk = (dir: string) => {
		if (!existsSync(dir)) return;
		for (const entry of readdirSync(dir, { withFileTypes: true })) {
			const full = path.join(dir, entry.name);
			if (entry.isDirectory()) walk(full);
			else if (entry.name.endsWith('.js')) chunks.push(readFileSync(full, 'utf8'));
		}
	};
	walk(path.join(STATIC, '_app'));
	return chunks.join('\n');
}

beforeAll(() => {
	rmSync(OUTPUT, { recursive: true, force: true });
	execFileSync('node', [path.join(WEBSITE_ROOT, 'node_modules/vite/bin/vite.js'), 'build'], {
		cwd: WEBSITE_ROOT,
		stdio: 'inherit',
		// Vitest exports NODE_ENV=test, which this subprocess inherits, and Vite
		// derives `isProduction` from `process.env.NODE_ENV || mode`. Left alone,
		// `import.meta.env.DEV` — and therefore SvelteKit's `dev` — comes out TRUE
		// in a `vite build`, so this suite validated an artifact Vercel never
		// produces. Harmless until something branched on `dev`; the analytics
		// wiring in `+layout.svelte` does, and picks the third-party debug script
		// when it reads true. Pinned so the build under test is the deployed one.
		env: { ...process.env, NODE_ENV: 'production' }
	});
	landingPage = readFileSync(path.join(STATIC, 'index.html'), 'utf8');
});

/**
 * The newsletter article pages, one per `src/content/articles/*.md`, each with
 * the `status` its front matter declares. This build runs without
 * `VERCEL_ENV`, so it is a preview build and every draft renders
 * (`$lib/articles/articles` showDrafts).
 */
function articlePages(): { name: string; status: string; kind: string }[] {
	const dir = path.join(WEBSITE_ROOT, 'src/content/articles');
	return readdirSync(dir)
		.filter((file) => file.endsWith('.md'))
		.map((file) => {
			const { fields } = splitFrontMatter(readFileSync(path.join(dir, file), 'utf8'), file);
			const slug = file.replace(/\.md$/, '');
			const { status, kind } = parseArticleMeta(fields, file, slug);
			return { name: `articles/${slug}.html`, status, kind };
		});
}

/**
 * Public Blob URLs the owner mapped in `media-urls.json`. Article media lives
 * there by owner ruling, so these, and only these, may load off-site.
 */
function mappedMediaUrls(): Set<string> {
	const file = path.join(WEBSITE_ROOT, 'src/content/articles/media-urls.json');
	return new Set(Object.values(JSON.parse(readFileSync(file, 'utf8')) as Record<string, string>));
}

const GOOGLE_TAG_SRC = 'https://www.googletagmanager.com/gtag/js?id=G-58NTDG8CNK';

describe('production build', () => {
	it('puts the decorative backdrop on every page', () => {
		for (const page of ['index.html', INSTALL_PAGE, MIGRATION_PAGE, ...toolPages()]) {
			const html = readFileSync(path.join(STATIC, page), 'utf8');
			expect(html, page).toMatch(/class="site-backdrop[^"]*" aria-hidden="true"/);
		}
		for (const [, file] of landingPage.matchAll(/(\/backdrop\/[\w-]+\.\w+)/g)) {
			expect(existsSync(path.join(STATIC, file)), file).toBe(true);
		}
	});

	it('emits the Vercel Build Output API layout', () => {
		expect(existsSync(path.join(OUTPUT, 'config.json'))).toBe(true);
		expect(existsSync(STATIC)).toBe(true);
	});

	it('prerenders the landing page, the docs root, and What’s new to static HTML', () => {
		expect(existsSync(path.join(STATIC, 'index.html'))).toBe(true);
		expect(existsSync(path.join(STATIC, 'docs.html'))).toBe(true);
		expect(existsSync(path.join(STATIC, 'whats-new.html'))).toBe(true);
	});

	/**
	 * Why: `+layout.svelte` sets the canonical link and `og:url` for every
	 * route from one `SITE_URL` (#8203). A unit test on the layout component
	 * cannot see what SvelteKit actually serialises into the head of a
	 * PRERENDERED page — this checks the real static artifact instead, for the
	 * root route and one hand-authored tool page.
	 * What: the exact canonical href and `og:url` content per route, plus
	 * `og:site_name`, read off the built HTML.
	 */
	it('emits a canonical link and og:url pointing at trustytools.dev', () => {
		const tool = TOOLS[0];
		const pages: [string, string][] = [
			['/', landingPage],
			[`/tools/${tool.slug}`, readFileSync(path.join(STATIC, `tools/${tool.slug}.html`), 'utf8')]
		];
		for (const [route, html] of pages) {
			const canonical = `${SITE_URL}${route}`;
			expect(html, `${route} canonical link`).toContain(
				`<link rel="canonical" href="${canonical}"`
			);
			expect(html, `${route} og:url`).toContain(`<meta property="og:url" content="${canonical}"`);
			expect(html, `${route} og:site_name`).toContain(
				'<meta property="og:site_name" content="trustytools.dev"'
			);
		}
	});

	// A page that renders its frame with no data is the failure the changelog
	// gate exists to prevent, and it would satisfy any "the file exists" check.
	// Both assertions below name content that can only come from a real
	// CHANGELOG.md, re-derived independently by `newestRelease`.
	it('renders real changelog content on /whats-new, not an empty frame', () => {
		const html = readFileSync(path.join(STATIC, 'whats-new.html'), 'utf8');
		const text = visibleText(html);
		for (const tool of RELEASED_FLAGSHIPS) {
			const { version, phrase } = newestRelease(tool.name);
			expect(html, `${tool.name} has no section anchor`).toContain(`id="${tool.name}"`);
			expect(text, `${tool.name} is missing version ${version}`).toContain(version);
			expect(text, `${tool.name} is missing its newest item`).toContain(phrase);
			expect(html, `${tool.name} does not link its changelog`).toContain(
				`/blob/main/crates/${tool.name}/CHANGELOG.md`
			);
		}
	});

	it('renders the What’s new strip on every RELEASED landing-page card, with real items', () => {
		const text = visibleText(landingPage);
		// trusty-analyze is released but not carded (`highlighted: false`).
		for (const tool of RELEASED_FLAGSHIPS.filter((f) => f.highlighted)) {
			const { version, phrase } = newestRelease(tool.name);
			expect(landingPage, `${tool.name} card has no All-changes link`).toContain(
				`href="/whats-new#${tool.name}"`
			);
			expect(text, `${tool.name} strip is missing version ${version}`).toContain(version);
			expect(text, `${tool.name} strip is missing its newest item`).toContain(phrase);
		}
	});

	it('prerenders exactly the manifest, one file per PAGE row', () => {
		expect(docPages().size).toBe(manifestRoutes().length);
		for (const route of manifestRoutes()) {
			expect(docPages().has(routeToArtifact(route))).toBe(true);
		}
	});

	// THE BOUNDARY, at the artifact level: an unlisted docs/ file produces no
	// output and no route entry, so nothing serves it.
	it('emits no artifact and no route for an unlisted docs/ file', () => {
		const adr = readdirSync(path.join(REPO_ROOT, 'docs/adr')).find((n) => n.endsWith('.md'))!;
		const slug = adr.replace(/\.md$/, '');
		expect(existsSync(path.join(REPO_ROOT, 'docs/adr', adr))).toBe(true);
		expect(existsSync(path.join(STATIC, 'docs/adr', `${slug}.html`))).toBe(false);
		expect([...docPages()].some((name) => name.includes('adr'))).toBe(false);
		expect(JSON.stringify(vercelConfig())).not.toContain('adr');
	});

	// `adapter-vercel` always provisions a catchall function, so the guarantee
	// that matters is that no PUBLISHED route depends on it: each one is an
	// override the CDN serves from disk.
	it('serves every manifest route from a static file, not the catchall function', () => {
		const overrides = Object.values(vercelConfig().overrides).map((o) => `/${o.path}`);
		for (const route of manifestRoutes()) {
			expect(overrides).toContain(route === '/' ? '/docs' : `/docs${route}`);
		}
	});

	// The published site loads everything it renders from its own origin:
	// content, CSS, fonts and scripts are all baked at build time. Anchor hrefs
	// are destinations a reader clicks, not requests — only subresources count.
	//
	// Vercel Web Analytics (#5097) is the one service the page now talks to, and
	// it does not appear here: `injectAnalytics` no-ops unless `browser`, so
	// prerendering emits no tag, and in `production` mode the beacon it appends
	// at hydration is the FIRST-PARTY `/_vercel/insights/script.js`. That is why
	// this list is still empty rather than carrying an exception — the assertion
	// below is deliberately unchanged. The runtime half is pinned by
	// 'wires analytics to a first-party path…' underneath.
	it('prerenders every flagship tool page to static HTML', () => {
		for (const name of toolPages()) {
			expect(existsSync(path.join(STATIC, name)), name).toBe(true);
		}
	});

	// Why: the assertion above proves only that a FILE exists. A page whose
	// component threw during prerender, or one wired to the wrong `Tool` record,
	// still writes an HTML shell and still passes it — and across the
	// hand-authored pages, a copy/paste that leaves two routes rendering the same
	// crate is the realistic failure, not a missing file. Nothing else in this
	// suite reads a tool page's body.
	// What: for each `TOOLS` entry, re-derives what that page must contain from
	// the same record the page renders from, and pins it to the route's own
	// artifact — the `<h1>` must name THAT crate, and the tagline, lede, install
	// command (none for an unreleased tool), and docs link must all be present.
	it('renders each flagship page from its own tool record, not a shell', () => {
		for (const tool of TOOLS) {
			const file = `tools/${tool.slug}.html`;
			const html = readFileSync(path.join(STATIC, file), 'utf8');

			const heading = html.match(/<h1\b[^>]*>([\s\S]*?)<\/h1>/);
			expect(heading, `${file} has no <h1>`).not.toBeNull();
			expect(heading?.[1], `${file} <h1>`).toContain(tool.name);

			const command = installCommand(tool);
			for (const copy of [tool.tagline, tool.lede, ...(command ? [command] : [])]) {
				expect(html, `${file} is missing ${JSON.stringify(copy)}`).toContain(copy);
			}
			// An unreleased tool offers no Install button and no command block.
			if (command === null) {
				expect(html, `${file} has an Install button`).not.toContain('href="#install"');
				const start = html.indexOf('id="install"');
				expect(start, `${file} has no Install section`).toBeGreaterThan(-1);
				const section = html.slice(start, html.indexOf('</section>', start));
				expect(section, `${file} has an install command block`).not.toContain('<pre');
			}
			if (tool.docsPath) {
				expect(html, `${file} does not link ${tool.docsPath}`).toContain(`href="${tool.docsPath}"`);
			}
		}
	});

	/**
	 * Why: the six markdown-driven flagship pages (#6960) can fail in a way no
	 * other assertion here sees — the shell prerenders, the hero fills from the
	 * tool record, and the BODY comes out empty because the markdown was not
	 * read. The Token savings section (renamed from "Cost savings" by #7179)
	 * is asserted by name on top of that, because it arrives through the
	 * include directive from a `docs/` file the page's own markdown does not
	 * otherwise quote: it is the one piece of copy that proves the include ran.
	 * What: for each markdown-driven slug, the rendered body's own prose read
	 * off the built artifact; then the included section, and the same source
	 * serving its `/docs` page too. The expected heading text is read from the
	 * source doc itself rather than hardcoded a second time, so a future
	 * rename only needs to happen once.
	 */
	it('renders each markdown-driven flagship body from its own source', () => {
		const opening: Record<string, string> = {
			'trusty-search': 'Three lanes, one ranking',
			'trusty-memory': 'A place to put what was learned',
			'trusty-mpm': 'One binary, one daemon, many sessions',
			'trusty-analyze': 'A sidecar, on purpose',
			'trusty-review': 'Context first, opinion second',
			'trusty-code': 'One harness per project',
			'trusty-assistants': 'Not yet released'
		};
		for (const [slug, heading] of Object.entries(opening)) {
			const file = `tools/${slug}.html`;
			const text = visibleText(readFileSync(path.join(STATIC, file), 'utf8'));
			expect(text, `${file} is missing its opening section`).toContain(heading);
		}
	});

	it('renders the Token savings section on /tools/trusty-mpm and at /docs', () => {
		const source = 'docs/trusty-mpm/statusline-savings.md';
		const sourcePath = path.join(REPO_ROOT, source);
		expect(existsSync(sourcePath), source).toBe(true);

		// Read the expected heading text off the doc itself — the single source
		// of truth for this section's title (renamed "Cost savings" -> "Token
		// savings" by #7179) — rather than hardcoding it a second time here.
		const heading = readFileSync(sourcePath, 'utf8').match(/^##\s+(.+)$/m)?.[1];
		expect(heading, `${source} has no level-2 heading`).toBeDefined();

		const tool = readFileSync(path.join(STATIC, 'tools/trusty-mpm.html'), 'utf8');
		expect(tool, `no ${heading} heading on the tool page`).toContain(`>${heading}</h2>`);
		expect(visibleText(tool), 'the section rendered as a bare heading').toContain(
			'still an estimate'
		);
		// One <h1> per page: the hero's. An included file's own title is dropped.
		expect(tool.match(/<h1\b/g) ?? [], 'more than one h1').toHaveLength(1);

		const docs = path.join(STATIC, 'docs/tools/trusty-mpm/statusline-savings.html');
		expect(existsSync(docs), 'the same source has no /docs page').toBe(true);
		expect(visibleText(readFileSync(docs, 'utf8'))).toContain(heading);
	});

	// The built pages, not the sources: one definition, linked once per page.
	it('links the MPM definition once from the home, migration and install pages', () => {
		const id = MPM_DEFINITION_HREF.split('#')[1];
		const tool = readFileSync(path.join(STATIC, 'tools/trusty-mpm.html'), 'utf8');
		expect(tool).toMatch(
			new RegExp(`<h2[^>]*id="${id}"[^>]*>MPM — Multi-Agent Project Manager</h2>`)
		);
		for (const name of ['index.html', MIGRATION_PAGE, INSTALL_PAGE]) {
			// Rendered tags only: the home page data also serializes article HTML.
			const html = readFileSync(path.join(STATIC, name), 'utf8').replace(
				/<script[\s\S]*?<\/script>/g,
				''
			);
			expect(html.split(`href="${MPM_DEFINITION_HREF}"`), name).toHaveLength(2);
		}
	});

	/**
	 * Why: this page exists to answer one question — is trusty-mpm a version of
	 * claude-mpm — and the failure that matters is the page prerendering as a
	 * frame with the disambiguation, the install lines, or the checklist missing.
	 * A file-exists check would pass on all three. The nav half is asserted with
	 * it for the same reason the audit page's is: a page nothing links to is a
	 * page nobody reaches, and nothing else here reads either file.
	 * What: the artifact, its own `<title>` (it does not use `ToolPage.svelte`,
	 * so nothing else pins that), the claims a reader came for, and the round
	 * trip from the nav and from `/tools/trusty-mpm`.
	 */
	it('prerenders the claude-mpm migration page and links it from the nav', () => {
		expect(existsSync(path.join(STATIC, MIGRATION_PAGE)), MIGRATION_PAGE).toBe(true);
		const html = readFileSync(path.join(STATIC, MIGRATION_PAGE), 'utf8');

		const title = html.match(/<title>([\s\S]*?)<\/title>/);
		expect(title?.[1], 'migration page title').toContain('claude-mpm');

		const text = visibleText(html);
		// The disambiguation is the page's reason to exist; a build that drops it
		// ships the exact confusion the page was written to end.
		expect(text, 'no disambiguation').toContain('not a fork');
		// The two install lines, and the daemon fleet the page is about.
		expect(text).toContain('tctl install trusty-mpm');
		for (const daemon of ['trusty-mpm', 'trusty-memory', 'trusty-search']) {
			expect(text, `${daemon} is not named`).toContain(daemon);
		}
		expect(text, 'tmux is not covered').toContain('tmux');
		expect(text, 'the verification step is missing').toContain('tm doctor');

		// The kuzu-memory section. Both targets are named because they do
		// different jobs — one rewrites config, the other moves data — and a
		// page carrying only one of them sends a reader away with half a
		// migration. The two required flags are asserted with `kuzu-data`
		// because the command hard-errors without them, so a page that omits
		// them documents an invocation that cannot run.
		expect(text, 'the config target is missing').toContain('trusty-memory migrate kuzu-memory');
		expect(text, 'the data target is missing').toContain('trusty-memory migrate kuzu-data');
		for (const flag of ['--from', '--palace', '--dry-run', '--limit']) {
			expect(text, `${flag} is not documented`).toContain(flag);
		}
		// The refusal caveat, and the predicate that stands in for the four.
		expect(text, 'the hot-predicate refusal is missing').toContain('is_alias_for');
		expect(text, 'kg_assert is not named as the deliberate path').toContain('kg_assert');

		// Reachable: from every page's nav/footer, and from the tool page.
		expect(landingPage, 'nav does not link the migration page').toContain(
			`href="${MIGRATION_ROUTE}"`
		);
		const toolPage = readFileSync(path.join(STATIC, 'tools/trusty-mpm.html'), 'utf8');
		expect(toolPage, 'trusty-mpm tool page does not link the migration page').toContain(
			`href="${MIGRATION_ROUTE}"`
		);
	});

	/**
	 * Why: `src/lib/install/render.test.ts` proves the walkthrough renders in
	 * jsdom. It cannot prove the route PRERENDERS — a page that only assembles
	 * after hydration ships nothing to a reader with JavaScript off and nothing
	 * to a crawler, and the whole point of holding the eight audiences in one
	 * static document is that they arrive as HTML.
	 * What: the artifact, its own `<title>` (it does not use `ToolPage.svelte`,
	 * so nothing else pins that), every install command from the data module,
	 * the macOS permission invariant read off the built panels, and the round
	 * trip from the landing page.
	 */
	it('prerenders every install audience, with the permission split intact', () => {
		expect(existsSync(path.join(STATIC, INSTALL_PAGE)), INSTALL_PAGE).toBe(true);
		const html = readFileSync(path.join(STATIC, INSTALL_PAGE), 'utf8');

		const title = html.match(/<title>([\s\S]*?)<\/title>/);
		expect(title?.[1], 'install page title').toContain('Install');

		const text = visibleText(html);
		for (const audience of AUDIENCES) {
			expect(text, `${audience.id} is missing`).toContain(audience.label);
			for (const step of audience.steps) {
				for (const block of step.commands) {
					expect(text, `${audience.id} → ${block.label}`).toContain(
						block.command.replace(/\s+/g, ' ')
					);
				}
			}
		}
		// The shared setup, rendered once above the picker.
		expect(text, 'the tctl bootstrap is missing').toContain(
			'curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh'
		);

		// `tm` and `ta` take the App Data category and must never be offered
		// the disk-wide one; trusty-search is the only product that gets it.
		for (const id of ['trusty-mpm', 'trusty-assistants']) {
			const panel = visibleText(installPanel(html, id));
			expect(panel.length, `${id} panel`).toBeGreaterThan(0);
			expect(panel, `${id} is offered Full Disk Access`).not.toContain('Full Disk Access');
			expect(panel, `${id} does not name its own category`).toContain('App Data');
		}
		expect(visibleText(installPanel(html, 'trusty-search'))).toContain('Full Disk Access');

		expect(landingPage, 'the landing page does not link the walkthrough').toContain(
			`href="${INSTALL_ROUTE}"`
		);
	});

	/**
	 * Why: the binary still ships under both `trusty-audit` and `taudit`, and the
	 * alias is being dropped. `src/lib/tools.test.ts` guards the RECORDS; this
	 * guards the rendered PAGES, which is where the prose actually lives.
	 * What: every built tool page's visible text, checked for the alias.
	 */
	it('names no retired binary alias in any tool page', () => {
		for (const name of toolPages()) {
			const text = visibleText(readFileSync(path.join(STATIC, name), 'utf8'));
			expect(text, `${name} names the taudit alias`).not.toContain('taudit');
		}
	});

	// `rel="canonical"` links are excluded from the `<link>` scan below: they are
	// a reference to this site's own URL (SITE_URL#8203), not a resource the
	// page fetches, so an absolute href there is correct rather than a leak.
	it('loads no subresource from a third-party origin', () => {
		for (const name of [
			'index.html',
			'docs.html',
			MIGRATION_PAGE,
			INSTALL_PAGE,
			...docPages(),
			...toolPages(),
			...articlePages().map((page) => page.name)
		]) {
			const html = readFileSync(path.join(STATIC, name), 'utf8');
			const linkHrefs = [...html.matchAll(/<link\b[^>]*>/g)]
				.filter((tag) => !/\brel="canonical"/.test(tag[0]))
				.map((tag) => /\bhref="([^"]+)"/.exec(tag[0])?.[1])
				.filter((href): href is string => Boolean(href));
			const subresources = [
				...html.matchAll(/<(?:script|img|source|iframe)\b[^>]*\bsrc="([^"]+)"/g)
			].map((match) => match[1]);
			// The Google tag (#8021) is the one sanctioned third-party script; it must
			// appear exactly once per page, and nothing else off-site may.
			const media = mappedMediaUrls();
			const offSite = [...subresources, ...linkHrefs].filter(
				(url) => /^(?:https?:)?\/\//.test(url) && !media.has(url.replaceAll('&amp;', '&'))
			);
			expect(offSite, `${name} loads ${offSite.join(', ')}`).toEqual([GOOGLE_TAG_SRC]);
			expect(html).not.toContain('@import url(http');
		}
	});

	// The HTML walk above cannot see this: the analytics beacon is appended by
	// client JS after hydration, so the only evidence is the bundle. `mode`
	// decides the origin — `production` selects Vercel's first-party proxy path,
	// `development` selects va.vercel-scripts.com. Dropping the `mode` argument,
	// or a build where SvelteKit's `dev` reads true, silently ships the
	// third-party one, and nothing else in this file would notice.
	it('wires analytics to a first-party path, never the third-party debug script', () => {
		const bundle = clientBundle();
		expect(bundle).toContain('/_vercel/insights/script.js');
		// Vite 8's minifier writes string literals as template literals, hence the backtick.
		expect(bundle).toMatch(/\{\s*mode:\s*["'`]production["'`]\s*,/);
		expect(bundle).not.toMatch(/\{\s*mode:\s*["'`]development["'`]\s*,/);
	});

	/**
	 * Why: a new download link that `describeDownload` does not accept goes
	 * uncounted without an error.
	 * What: every link in the built pages that names an archive, a `/downloads/`
	 * path or a release asset must be eligible. The Architect plugin is the one
	 * known today, which also proves the scan finds links in rendered markdown.
	 */
	it('counts every file download the site links', () => {
		const looksLikeFile =
			/\/downloads\/|\/releases\/(?:latest\/)?download\/|\.(?:zip|t?gz|xz|dmg|pkg|deb|rpm|exe|msi|whl)(?:[?#]|$)/i;
		const pages = readdirSync(STATIC, { recursive: true, encoding: 'utf8' }).filter((name) =>
			name.endsWith('.html')
		);
		const files = new Set<string>();
		for (const name of pages) {
			const html = readFileSync(path.join(STATIC, name), 'utf8');
			for (const [, href] of html.matchAll(/<a\b[^>]*\bhref="([^"]+)"/g)) {
				if (looksLikeFile.test(href)) files.add(href);
			}
		}
		expect([...files]).toContain('/downloads/architect-communication-0.1.0.zip');
		for (const href of files) {
			expect(describeDownload(href, SITE_URL), `${href} is not counted`).not.toBeNull();
		}
	});

	it('renders real documentation, with rewritten links and no blob/main', () => {
		const intro = readFileSync(path.join(STATIC, 'docs.html'), 'utf8');
		expect(intro).toContain('doc-prose');
		expect(intro).toContain('trusty-tools documentation');
		for (const name of docPages()) {
			const html = readFileSync(path.join(STATIC, name), 'utf8');
			expect(html.includes('/blob/main/'), `${name} links to blob/main`).toBe(false);
			// A relative `.md` href means a link the rewriter missed. Permalinks
			// legitimately end in `.md`, so only non-absolute ones are a defect.
			const unrewritten = [...html.matchAll(/href=\\?"((?!https?:|#|\/)[^"\\]*\.md)/g)];
			expect(
				unrewritten.map((m) => m[1]),
				`${name} has unrewritten links`
			).toEqual([]);
		}
	});

	it('ships the self-hosted fonts and references no external font host', () => {
		expect(existsSync(path.join(STATIC, 'fonts/ibm-plex-sans-var.woff2'))).toBe(true);
		expect(existsSync(path.join(STATIC, 'fonts/OFL-IBMPlexSans.txt'))).toBe(true);
		expect(landingPage).not.toContain('fonts.googleapis.com');
		expect(landingPage).not.toContain('fonts.gstatic.com');
	});

	/**
	 * Why: owner request 2026-12-06 (Architect correction) — the tab keeps the
	 * robot-head favicon, and the header logo is the dashboard's header mark
	 * (`svg.mark` in its `div.brand`) drawn in this site's theme colours.
	 * What: the landing page links `favicon.svg`, which still draws the robot
	 * mouth; the first `<svg>` in the header's home link has the dashboard
	 * mark's viewBox and shape geometry (colour attributes stripped, compared in
	 * order), and every colour comes from a `foundry-*` token class, with no
	 * literal hex and no `fill`/`stroke` value other than `none`.
	 * Test: this case.
	 */
	it('keeps the robot favicon and draws the dashboard header mark in theme tokens', () => {
		const COLOUR = new Set(['class', 'fill', 'stroke']);
		const parse = (svg: string) =>
			[...svg.matchAll(/<(rect|path|circle)\b([^>]*?)\/?>/g)].map((m) => ({
				el: m[1],
				attrs: [...m[2].matchAll(/([\w-]+)=["']([^"']*)["']/g)].map((a) => [a[1], a[2]])
			}));
		const geometry = (svg: string) =>
			parse(svg).map(
				({ el, attrs }) =>
					`${el} ${attrs
						.filter(([k]) => !COLOUR.has(k))
						.map(([k, v]) => `${k}=${v}`)
						.sort()
						.join(' ')}`
			);

		expect(landingPage).toMatch(/<link rel="icon" href="[^"]*favicon\.svg" type="image\/svg\+xml"/);
		const favicon = readFileSync(path.join(STATIC, 'favicon.svg'), 'utf8');
		expect(
			geometry(favicon).some((s) => s.includes('d=M23 45L27 48L23 51')),
			'favicon lost the robot mouth'
		).toBe(true);

		const header = landingPage.match(/<header\b[\s\S]*?<\/header>/)?.[0] ?? '';
		const logo = header.match(/<a href="\/"[^>]*>[\s\S]*?(<svg\b[\s\S]*?<\/svg>)/)?.[1] ?? '';
		expect(logo, 'header home link has no svg logo').toContain('viewBox="0 0 64 64"');
		// The dashboard mark's shapes, top to bottom: antenna, head, eyes, mouth,
		// neck, base plate and its three slots.
		expect(geometry(logo)).toEqual([
			'path d=M32 13V6 stroke-width=3',
			'rect height=6 rx=1.5 width=6 x=29 y=1',
			'rect height=30 rx=6 width=40 x=12 y=13',
			'rect height=7 rx=1 width=7 x=20 y=23',
			'rect height=7 rx=1 width=7 x=37 y=23',
			'path d=M25 35h14 stroke-linecap=square stroke-width=3',
			'rect height=8 rx=2 width=5 x=15 y=41',
			'rect height=8 rx=2 width=5 x=44 y=41',
			'rect height=13 rx=4 width=56 x=4 y=47',
			'rect height=5 rx=1 width=12 x=10 y=51',
			'rect height=5 rx=1 width=12 x=26 y=51',
			'rect height=5 rx=1 width=12 x=42 y=51'
		]);
		expect(logo, 'header logo carries a literal hex colour').not.toMatch(/#[0-9a-f]{3,8}\b/i);
		for (const { el, attrs } of parse(logo)) {
			const a = Object.fromEntries(attrs);
			for (const k of ['fill', 'stroke']) {
				if (k in a) expect(a[k], `${el} ${k} is not a token`).toBe('none');
			}
			expect(a.class ?? '', `${el} has no theme-token colour class`).toMatch(
				/\b(fill|stroke)-foundry-[\w-]+/
			);
		}
	});

	it('renders real landing-page content, not a shell', () => {
		expect(landingPage).toContain('trusty-search');
		expect(landingPage).toContain('Six flagship tools');
		expect(landingPage).toContain('brew tap bobmatnyc/trusty');
		for (const tool of FLAGSHIPS) {
			expect(landingPage, tool.slug).toContain(`/tools/${tool.slug}`);
		}
	});

	// Six cards, no UNIT numbering, and trusty-analyze off the cards while its
	// own page stays.
	it('cards the six highlighted tools with no UNIT stamp', () => {
		expect(FLAGSHIPS).toHaveLength(6);
		expect(landingPage).not.toMatch(/UNIT \d/);
		expect(landingPage, 'trusty-analyze still carded').not.toContain(
			'href="/tools/trusty-analyze"'
		);
		expect(existsSync(path.join(STATIC, 'tools/trusty-analyze.html'))).toBe(true);
		expect(visibleText(landingPage)).toContain('Not yet released');
		// The intro names the same count as the heading.
		expect(visibleText(landingPage)).toContain('six flagship tools for');
		// The lead card's screenshot carried scrambled sample text with no caption.
		// Rendered tags only: the page data also serializes each article's HTML.
		expect(landingPage).not.toMatch(/<img\b[^>]*S3-goals-directed\.png/);
		for (const name of toolPages()) {
			expect(readFileSync(path.join(STATIC, name), 'utf8'), name).not.toMatch(/UNIT \d/);
		}
	});

	/**
	 * #8507: tga and trusty-audit moved to their own site, not yet live. The
	 * note must name the destination as plain text (no clickable link to a
	 * domain that currently fails TLS) and link the repository instead.
	 */
	it('notes where tga and trusty-audit moved, linking the repository', () => {
		const text = visibleText(landingPage);
		expect(text).toContain('tga.trustytools.dev');
		expect(landingPage, 'a live link to the not-yet-live domain').not.toContain(
			'href="https://tga.trustytools.dev'
		);
		expect(landingPage, 'link to the repository').toContain(
			'href="https://github.com/bobmatnyc/trusty-git-analytics"'
		);
	});

	// The noindex tag follows each article's own `status`: drafts carry it,
	// ready articles must not. The draft branch is also pinned on a fixture in
	// `src/routes/articles/[slug]/article-page.test.ts`, so it stays proven
	// when the real collection holds no draft.
	it('prerenders every article page, drafts included, noindex on drafts only', () => {
		const pages = articlePages();
		expect(pages.map((page) => page.name).sort()).toEqual(
			DELIVERY_ORDER.map((slug) => `articles/${slug}.html`).sort()
		);
		for (const { name, status, kind } of pages) {
			const html = readFileSync(path.join(STATIC, name), 'utf8');
			expect((html.match(/<h1\b/g) ?? []).length, name).toBe(1);
			expect(html, name).toContain('class="doc-prose article-prose');
			// A tutorial links back to its own list, not the home page.
			expect(html, name).toContain(kind === 'tutorial' ? 'href="/tutorials"' : 'href="/#articles"');
			if (status === 'draft') {
				expect(html, name).toContain('<meta name="robots" content="noindex"');
			} else {
				expect(html, name).not.toContain('name="robots"');
			}
		}
	});

	// Owner ruling D28: no film footage on the site, so the Architect names no
	// video and renders no video box. The video branches are pinned on a fixture
	// in `src/lib/components/ArticleMedia.test.ts`.
	it('renders no video box on the Architect page, and rewrites bare-slug links', () => {
		const html = readFileSync(path.join(STATIC, 'articles/the-architect.html'), 'utf8');
		expect(html).not.toContain('Video coming');
		expect(html).not.toContain('<video');
		const factory = readFileSync(path.join(STATIC, 'articles/factory-mode.html'), 'utf8');
		expect(factory, 'a bare-slug link rewritten').toContain('href="/articles/the-architect"');
	});

	it('leads the landing page with the newsletter and keeps install one click away', () => {
		expect(landingPage).toContain('id="articles"');
		expect(landingPage).toContain('href="/articles/the-architect"');
		expect(landingPage).toContain('href="#install"');
		expect(landingPage).toContain('href="/install"');
		expect(landingPage.indexOf('id="articles"')).toBeLessThan(
			landingPage.indexOf('id="flagships"')
		);
	});

	it('sets the theme class before first paint', () => {
		// The anti-flash snippet must survive the build inlined in the HTML.
		expect(landingPage).toContain("classList.toggle('dark'");
	});
});
