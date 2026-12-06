/**
 * Why: one route serves every newsletter article, so adding an article is one
 * markdown file and no code.
 * What: `entries` lists the articles this build renders (drafts only outside
 * Vercel production), and `load` hands one to the page. A production build
 * with no `ready` article emits no page here; `vite.config.ts` lets exactly
 * this route go unseen for that case.
 * Test: `tests/build-smoke.test.ts` (`prerenders every article page`).
 */

import { error } from '@sveltejs/kit';
import type { EntryGenerator, PageServerLoad } from './$types';
import { loadArticles } from '$lib/articles/source';

export const prerender = true;

export const entries: EntryGenerator = () => loadArticles().map(({ slug }) => ({ slug }));

export const load: PageServerLoad = ({ params }) => {
	const article = loadArticles().find((candidate) => candidate.slug === params.slug);
	if (!article) error(404, 'That article does not exist.');
	return { article };
};
