/**
 * Why: the article routes need the real collection, bundled at build time so
 * no route reads the filesystem (adapter-vercel's function bundle carries no
 * repository).
 * What: `import.meta.glob` pulls every `src/content/articles/*.md` and the
 * media map into the bundle; `loadArticles()` builds the site once per process,
 * showing drafts unless `VERCEL_ENV` is `production` (see `showDrafts`).
 * Test: `articles.corpus.test.ts` builds the same files through
 * `buildArticleSite`; `tests/build-smoke.test.ts` checks the emitted pages.
 */

import { dev } from '$app/env';

import { buildArticleSite, showDrafts, type Article } from './articles';
import { parseMediaMap } from './media';

const files = import.meta.glob('/src/content/articles/*.md', {
	query: '?raw',
	import: 'default',
	eager: true
}) as Record<string, string>;

const mediaJson = import.meta.glob('/src/content/articles/media-urls.json', {
	import: 'default',
	eager: true
}) as Record<string, unknown>;

let cached: Article[] | undefined;

/** The articles this build renders, newest first. */
export function loadArticles(): Article[] {
	if (cached) return cached;
	const media = parseMediaMap(Object.values(mediaJson)[0] ?? {});
	const sources = Object.entries(files).map(([file, raw]) => ({
		file: `website${file}`,
		raw
	}));
	cached = buildArticleSite(sources, media, showDrafts(process.env.VERCEL_ENV, dev));
	return cached;
}
