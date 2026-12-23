import { describe, expect, it } from 'vitest';

import { FrontMatterError, parseArticleMeta, splitFrontMatter } from './frontmatter';

const VALID = [
	'---',
	'title: "The Architect: One Session"',
	'slug: the-architect',
	'date: 2026-12-05',
	"summary: 'It''s a summary.'",
	'kind: feature',
	'status: draft',
	'coming: "2.0.0"',
	'hero: S1.png',
	'hero_alt: "The decisions list"',
	'video: film.mp4',
	'video_poster: poster.jpg',
	'author: Ada Example',
	'---',
	'',
	'Body text.'
].join('\n');

function problemsOf(run: () => unknown): string[] {
	try {
		run();
	} catch (error) {
		if (error instanceof FrontMatterError) return error.problems;
		throw error;
	}
	throw new Error('expected a FrontMatterError');
}

function metaFrom(lines: string[], slug = 'the-architect') {
	const { fields } = splitFrontMatter(['---', ...lines, '---', 'body'].join('\n'), 'x.md');
	return () => parseArticleMeta(fields, 'x.md', slug);
}

const BASE = ['title: T', 'slug: the-architect', 'summary: S', 'kind: how-to', 'status: ready'];

describe('splitFrontMatter + parseArticleMeta', () => {
	it('reads every agreed field, unquoting values that contain a colon', () => {
		const { fields, body } = splitFrontMatter(VALID, 'the-architect.md');
		const meta = parseArticleMeta(fields, 'the-architect.md', 'the-architect');
		expect(meta).toEqual({
			title: 'The Architect: One Session',
			slug: 'the-architect',
			date: '2026-12-05',
			summary: "It's a summary.",
			kind: 'feature',
			status: 'draft',
			coming: '2.0.0',
			hero: 'S1.png',
			heroAlt: 'The decisions list',
			video: 'film.mp4',
			videoPoster: 'poster.jpg',
			author: 'Ada Example'
		});
		expect(body.trim()).toBe('Body text.');
	});

	it('accepts an empty date and defaults every optional field to empty', () => {
		const meta = metaFrom([...BASE, 'date:'])();
		expect(meta.date).toBe('');
		expect(meta.coming).toBe('');
		expect(meta.hero).toBe('');
	});

	it('lists every missing required field at once', () => {
		expect(metaFrom(['slug: the-architect'])).toThrow(FrontMatterError);
		expect(problemsOf(metaFrom(['slug: the-architect']))).toEqual([
			'`title` is missing or empty',
			'`summary` is missing or empty',
			'`kind` is missing or empty',
			'`status` is missing or empty'
		]);
	});

	it.each([
		['kind: essay', 'kind `essay` is not one of feature | how-to | guide | tutorial'],
		['status: published', 'status `published` is not one of draft | ready']
	])('rejects %s', (line, problem) => {
		const lines = BASE.filter((base) => base.split(':')[0] !== line.split(':')[0]);
		expect(problemsOf(metaFrom([...lines, line]))).toEqual([problem]);
	});

	it('reads a tutorial with its order, and leaves order unset when absent', () => {
		const meta = metaFrom([
			...BASE.filter((l) => !l.startsWith('kind')),
			'kind: tutorial',
			'order: 2'
		])();
		expect(meta.kind).toBe('tutorial');
		expect(meta.order).toBe(2);
		expect(metaFrom(BASE)().order).toBeUndefined();
	});

	it.each(['two', '1.5', '-1'])('rejects order %s', (order) => {
		expect(problemsOf(metaFrom([...BASE, `order: ${order}`]))).toEqual([
			`order \`${order}\` is not a whole number`
		]);
	});

	it('rejects a slug that disagrees with the filename, a bad date, an unknown key, and a hero with no alt', () => {
		expect(
			problemsOf(metaFrom([...BASE, 'date: 5 Dec', 'tags: x', 'hero: a.png'], 'other'))
		).toEqual([
			'unknown field `tags`',
			'slug `the-architect` does not match the filename `other.md`',
			'date `5 Dec` is not YYYY-MM-DD',
			'`hero` is set but `hero_alt` is empty'
		]);
	});

	it('rejects a file with no front matter, no closing fence, a malformed line, or a repeated key', () => {
		expect(problemsOf(() => splitFrontMatter('# Title', 'x.md'))).toEqual([
			'no front matter: line 1 is not `---`'
		]);
		expect(problemsOf(() => splitFrontMatter('---\ntitle: T\n', 'x.md'))).toEqual([
			'front matter has no closing `---`'
		]);
		expect(
			problemsOf(() => splitFrontMatter('---\ntitle T\ntitle: a\ntitle: b\n---\n', 'x.md'))
		).toEqual(['line 2 is not `key: value`', '`title` is set twice']);
	});
});
