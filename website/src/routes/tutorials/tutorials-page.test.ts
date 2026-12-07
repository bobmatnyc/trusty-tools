import { afterEach, describe, expect, it } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';

import { buildArticleSite, tutorialList, type ArticleSource } from '$lib/articles/articles';
import { parseMediaMap } from '$lib/articles/media';
import TutorialsPage from './+page.svelte';

/**
 * Why: no real tutorial exists yet (the writing project delivers them later),
 * so the build smoke test cannot see a populated `/tutorials`. A fixture
 * collection pins what the page lists.
 * What: builds a mixed fixture collection through the real pipeline, runs the
 * page's own `tutorialList`, mounts the page, and reads the rendered rows.
 * Test: this file.
 */

function source(slug: string, fields: Record<string, string>): ArticleSource {
	const all: Record<string, string> = {
		title: `Title ${slug}`,
		slug,
		summary: `Summary ${slug}`,
		status: 'ready',
		...fields
	};
	return {
		file: `website/src/content/articles/${slug}.md`,
		raw: ['---', ...Object.entries(all).map(([k, v]) => `${k}: ${v}`), '---', 'Body.'].join('\n')
	};
}

let mounted: Record<string, unknown> | undefined;

function render(sources: ArticleSource[]): HTMLElement {
	const tutorials = tutorialList(buildArticleSite(sources, parseMediaMap({}), true));
	const target = document.createElement('div');
	document.body.appendChild(target);
	mounted = mount(TutorialsPage, { target, props: { data: { tutorials } } as never });
	flushSync();
	return target;
}

afterEach(() => {
	if (mounted) unmount(mounted);
	mounted = undefined;
	document.body.innerHTML = '';
});

describe('/tutorials page', () => {
	it('lists only tutorials, in order, each with title, summary and article link', () => {
		const page = render([
			source('fixture-feature', { kind: 'feature' }),
			source('fixture-second', { kind: 'tutorial', order: '2' }),
			source('fixture-how-to', { kind: 'how-to' }),
			source('fixture-first', { kind: 'tutorial', order: '1' })
		]);
		const rows = [...page.querySelectorAll('li')];
		expect(rows.map((row) => row.querySelector('h3 a')?.getAttribute('href'))).toEqual([
			'/articles/fixture-first',
			'/articles/fixture-second'
		]);
		expect(rows.map((row) => row.querySelector('h3')?.textContent?.trim())).toEqual([
			'Title fixture-first',
			'Title fixture-second'
		]);
		expect(rows[0].textContent).toContain('Summary fixture-first');
	});

	it('says so when there is no tutorial', () => {
		const page = render([source('fixture-feature', { kind: 'feature' })]);
		expect(page.querySelectorAll('li')).toHaveLength(0);
		expect(page.textContent).toContain('No tutorials are published yet.');
	});
});
