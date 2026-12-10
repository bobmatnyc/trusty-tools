/**
 * Why: tutorials are articles with `kind: tutorial`, read in sequence, so they
 * get their own list instead of a home-page group.
 * What: the `kind: tutorial` articles this build renders, by `order`. Drafts
 * follow the collection's rule (`showDrafts`); each tutorial page is served by
 * `/articles/[slug]`.
 * Test: `src/lib/articles/articles.test.ts` (`tutorialList`);
 * `tutorials-page.test.ts` renders the list.
 */

import { tutorialList } from '$lib/articles/articles';
import { loadArticles } from '$lib/articles/source';
import type { PageServerLoad } from './$types';

export const prerender = true;

export const load: PageServerLoad = () => ({ tutorials: tutorialList(loadArticles()) });
