/**
 * Why: the article files come from the writing repo and change without any
 * code change, so the checks worth pinning against the REAL files are the ones
 * a build could otherwise fail on, or ship wrong: bad front matter, a link to
 * an article that does not exist, raw HTML. This reads
 * `website/src/content/articles/**`, so it is a CORPUS suite (#8272).
 * What: builds every article in preview mode and in production mode through
 * `buildArticleSite`, the same path `source.ts` uses at build time.
 * Test: this file.
 */

import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { describe, expect, it } from 'vitest';

import { findRepoRoot } from '../docs/repo';
import { buildArticleSite, DELIVERY_ORDER, homeSections } from './articles';
import { parseMediaMap } from './media';

const DIR = 'website/src/content/articles';
const root = findRepoRoot();
const sources = readdirSync(path.join(root, DIR))
	.filter((name) => name.endsWith('.md'))
	.map((name) => ({
		file: `${DIR}/${name}`,
		raw: readFileSync(path.join(root, DIR, name), 'utf8')
	}));
const media = parseMediaMap(
	JSON.parse(readFileSync(path.join(root, DIR, 'media-urls.json'), 'utf8'))
);

describe('the real article collection', () => {
	it('builds every article in a preview, in delivery order while undated', () => {
		const built = buildArticleSite(sources, media, true);
		expect(built.map((article) => article.slug)).toEqual(DELIVERY_ORDER);
		for (const article of built) {
			expect(article.html.length, article.slug).toBeGreaterThan(1000);
			expect(article.html, article.slug).not.toMatch(/href="[a-z0-9-]+(?:\.md)?(?:#[^"]*)?"/);
		}
	});

	it('renders only `ready` articles in production', () => {
		const ready = sources.filter((source) => /^status: ready$/m.test(source.raw)).length;
		expect(buildArticleSite(sources, media, false)).toHaveLength(ready);
	});

	it('leads the home page with the Architect and lists the coming features', () => {
		const sections = homeSections(buildArticleSite(sources, media, true));
		expect(sections.lead?.slug).toBe('the-architect');
		// trusty-summarizer left Coming once it was released.
		expect(sections.coming.map((article) => article.slug)).toEqual(['trusty-assistants']);
		expect(sections.howTos.map((article) => article.slug)).toEqual([
			'session-restarts',
			'using-chatgpt-with-the-architect'
		]);
	});

	it('resolves the Architect screenshots through the map, or shows a placeholder for each', () => {
		const architect = buildArticleSite(sources, media, true).find(
			(article) => article.slug === 'the-architect'
		)!;
		const images = (architect.html.match(/<img /g) ?? []).length;
		const boxes = (architect.html.match(/class="article-placeholder"/g) ?? []).length;
		expect(images + boxes).toBe(5);
		// S1 (the decisions list) was dropped from the ready copy; no file names it.
		for (const source of sources) {
			expect(source.raw, source.file).not.toContain('S1-decisions-list');
		}
		expect(architect.html).not.toContain('S1-decisions-list');
		expect(JSON.stringify([...media])).not.toContain('S1-decisions-list');
	});

	// Drafts gain and lose `[CONFIRM ...]` notes as the writer resolves them, so
	// this pins the count against the source rather than a fixed article.
	it('highlights exactly as many [CONFIRM] notes as each source carries', () => {
		const built = buildArticleSite(sources, media, true);
		for (const article of built) {
			const raw = sources.find((source) => source.file.endsWith(`/${article.slug}.md`))!.raw;
			const notes = (raw.match(/\[CONFIRM/g) ?? []).length;
			const marks = (article.html.match(/<mark class="article-confirm">/g) ?? []).length;
			expect(marks, article.slug).toBe(notes);
		}
	});
});
