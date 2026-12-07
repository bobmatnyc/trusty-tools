import { describe, expect, it } from 'vitest';

import {
	buildArticleSite,
	formatDate,
	homeSections,
	showDrafts,
	tutorialList,
	type ArticleSource
} from './articles';
import { parseMediaMap } from './media';

function source(slug: string, fields: Record<string, string>, body = 'Body.'): ArticleSource {
	const all: Record<string, string> = {
		title: `Title ${slug}`,
		slug,
		summary: `Summary ${slug}`,
		kind: 'feature',
		status: 'draft',
		...fields
	};
	const lines = Object.entries(all).map(([key, value]) => `${key}: ${value}`);
	return {
		file: `website/src/content/articles/${slug}.md`,
		raw: ['---', ...lines, '---', body].join('\n')
	};
}

const NO_MEDIA = parseMediaMap({});

describe('showDrafts', () => {
	it.each([
		['production', false, false],
		['preview', false, true],
		['development', false, true],
		[undefined, false, true],
		['production', true, true]
	])('VERCEL_ENV=%s dev=%s → %s', (env, dev, expected) => {
		expect(showDrafts(env, dev)).toBe(expected);
	});
});

describe('buildArticleSite', () => {
	const sources = [
		source('a-ready', { status: 'ready' }, 'Links to [b](b-draft).'),
		source('b-draft', {}, 'Links to [a](a-ready). [CONFIRM: x]')
	];

	it('production hides drafts and unwraps links to them', () => {
		const built = buildArticleSite(sources, NO_MEDIA, false);
		expect(built.map((article) => article.slug)).toEqual(['a-ready']);
		expect(built[0].html).toBe('<p>Links to b.</p>');
	});

	it('a preview renders drafts and links between them', () => {
		const built = buildArticleSite(sources, NO_MEDIA, true);
		expect(built.map((article) => article.slug)).toEqual(['a-ready', 'b-draft']);
		expect(built[0].html).toContain('href="/articles/b-draft"');
		expect(built[1].html).toContain('<mark class="article-confirm">');
	});

	it('resolves hero, video and poster through the media map, leaving unmapped ones undefined', () => {
		const media = parseMediaMap({ 'a/hero.png': 'https://blob.example/hero.png' });
		const [article] = buildArticleSite(
			[
				source('a', { hero: 'hero.png', hero_alt: 'Alt', video: 'film.mp4', video_poster: 'p.jpg' })
			],
			media,
			true
		);
		expect(article.heroUrl).toBe('https://blob.example/hero.png');
		expect(article.videoUrl).toBeUndefined();
		expect(article.posterUrl).toBeUndefined();
		expect(article.video).toBe('film.mp4');
	});

	it('fails on a duplicate slug', () => {
		const twin = { ...source('a', {}), file: 'website/src/content/articles/a.md' };
		expect(() => buildArticleSite([source('a', {}), twin], NO_MEDIA, true)).toThrow(/used twice/);
	});
});

describe('homeSections', () => {
	it('leads with the newest feature and files the rest once each, newest first', () => {
		const built = buildArticleSite(
			[
				source('old-feature', { date: '2026-01-01' }),
				source('new-feature', { date: '2026-12-01' }),
				source('coming-early', { date: '2026-02-01', coming: '2.0.0' }),
				source('coming-late', { date: '2026-11-01', coming: '2.0.0' }),
				source('how', { kind: 'how-to' }),
				source('guide', { kind: 'guide', date: '2026-03-01' })
			],
			NO_MEDIA,
			true
		);
		const sections = homeSections(built);
		const slugs = (list: { slug: string }[]) => list.map((article) => article.slug);
		expect(sections.lead?.slug).toBe('new-feature');
		expect(slugs(sections.coming)).toEqual(['coming-late', 'coming-early']);
		expect(slugs(sections.features)).toEqual(['old-feature']);
		expect(slugs(sections.howTos)).toEqual(['how']);
		expect(slugs(sections.guides)).toEqual(['guide']);
	});

	it('leaves tutorials out of every group, even a tutorial marked coming', () => {
		const built = buildArticleSite(
			[
				source('feature', { date: '2026-01-01' }),
				source('tutorial-newest', { kind: 'tutorial', order: '1', date: '2026-12-01' }),
				source('tutorial-coming', { kind: 'tutorial', order: '2', coming: '2.0.0' })
			],
			NO_MEDIA,
			true
		);
		const sections = homeSections(built);
		const all = [
			sections.lead,
			...sections.coming,
			...sections.features,
			...sections.howTos,
			...sections.guides
		];
		expect(all.map((article) => article?.slug)).toEqual(['feature']);
	});

	it('is empty when nothing renders', () => {
		expect(homeSections([])).toEqual({
			lead: undefined,
			coming: [],
			features: [],
			howTos: [],
			guides: []
		});
	});
});

describe('tutorialList', () => {
	const sources = [
		source('feature', {}),
		source('third', { kind: 'tutorial', order: '3', status: 'ready' }),
		source('first', { kind: 'tutorial', order: '1', status: 'ready' }),
		source('unordered', { kind: 'tutorial', status: 'ready' }),
		source('second', { kind: 'tutorial', order: '2', date: '2026-12-01' }),
		source('guide', { kind: 'guide', status: 'ready' })
	];

	it('lists only tutorials, by order, unordered last', () => {
		const list = tutorialList(buildArticleSite(sources, NO_MEDIA, true));
		expect(list.map((article) => article.slug)).toEqual(['first', 'second', 'third', 'unordered']);
	});

	it('drops a draft tutorial in production, by the collection draft rule', () => {
		const list = tutorialList(buildArticleSite(sources, NO_MEDIA, false));
		expect(list.map((article) => article.slug)).toEqual(['first', 'third', 'unordered']);
	});
});

describe('formatDate', () => {
	it('formats in UTC and leaves an unset date empty', () => {
		expect(formatDate('2026-12-05')).toBe('5 December 2026');
		expect(formatDate('')).toBe('');
	});
});
