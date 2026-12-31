/**
 * Why: the home page is a newsletter: a lead feature, a "Coming" list, and
 * sections by kind, all derived from `src/content/articles/*.md`. Production
 * must render only `status: ready`; previews render drafts too, so the owner
 * reads a draft on its preview before it can reach production.
 *
 * What: pure functions over already-read sources: `buildArticleSite` parses
 * every file, drops drafts unless `preview`, renders each body, resolves the
 * hero/video/poster through the media map, and sorts newest first.
 * `homeSections` groups the result for the home page, tutorials excluded;
 * `tutorialList` is the `/tutorials` page's list. No filesystem access
 * here; `source.ts` supplies the files.
 *
 * Test: `articles.test.ts`; the real corpus in `articles.corpus.test.ts`.
 */

import { parseArticleMeta, splitFrontMatter, type ArticleMeta } from './frontmatter';
import { mediaUrl, type MediaMap } from './media';
import { renderArticleBody } from './render';

/**
 * Tie-break for articles with the same (often still empty) date: the order the
 * writer delivered them in. A slug not listed sorts after these, by name.
 */
export const DELIVERY_ORDER: readonly string[] = [
	'trusty-cloud',
	'the-architect',
	'factory-mode',
	'intent-ledger',
	'session-restarts',
	'trusty-summarizer',
	'trusty-browser',
	'trusty-code',
	'trusty-assistants',
	'trusty-voice',
	'using-chatgpt-with-the-architect',
	'install-trusty-tools',
	'set-up-a-project',
	'sdlc-with-github'
];

export interface ArticleSource {
	/** Repo-relative path, for error messages. */
	file: string;
	raw: string;
}

export interface Article extends ArticleMeta {
	html: string;
	/** Resolved public URLs; `undefined` when the media map has no entry yet. */
	heroUrl?: string;
	videoUrl?: string;
	posterUrl?: string;
}

/**
 * Drafts show everywhere except Vercel production. `VERCEL_ENV` is
 * `production`, `preview` or `development` on Vercel and unset elsewhere, so a
 * local or CI build shows drafts too; `dev` covers `vite dev`.
 */
export function showDrafts(vercelEnv: string | undefined, dev: boolean): boolean {
	return dev || vercelEnv !== 'production';
}

/** The filename stem of `.../<slug>.md`. */
function stem(file: string): string {
	return (file.split('/').pop() ?? file).replace(/\.md$/, '');
}

function rank(slug: string): number {
	const at = DELIVERY_ORDER.indexOf(slug);
	return at === -1 ? DELIVERY_ORDER.length : at;
}

/** Newest date first, undated last, then delivery order, then slug. */
export function compareNewestFirst(a: ArticleMeta, b: ArticleMeta): number {
	if (a.date !== b.date) {
		if (!a.date) return 1;
		if (!b.date) return -1;
		return a.date < b.date ? 1 : -1;
	}
	return rank(a.slug) - rank(b.slug) || a.slug.localeCompare(b.slug);
}

/** Every parsed meta, then only those this build renders. */
export function visibleMetas(metas: ArticleMeta[], preview: boolean): ArticleMeta[] {
	return metas.filter((meta) => preview || meta.status === 'ready');
}

/**
 * Parses, filters and renders the collection. Throws on the first file whose
 * front matter or body fails; a duplicate slug fails too.
 */
export function buildArticleSite(
	sources: ArticleSource[],
	media: MediaMap,
	preview: boolean
): Article[] {
	const parsed = sources.map((source) => {
		const { fields, body } = splitFrontMatter(source.raw, source.file);
		return { meta: parseArticleMeta(fields, source.file, stem(source.file)), body, source };
	});
	const known = new Set<string>();
	for (const { meta, source } of parsed) {
		if (known.has(meta.slug))
			throw new Error(`${source.file}: slug \`${meta.slug}\` is used twice`);
		known.add(meta.slug);
	}

	const shown = parsed.filter(({ meta }) => visibleMetas([meta], preview).length === 1);
	const linkable = new Set(shown.map(({ meta }) => meta.slug));

	return shown
		.map(({ meta, body, source }) => ({
			...meta,
			html: renderArticleBody(body, source.file, {
				slug: meta.slug,
				linkable,
				known,
				media,
				preview
			}),
			heroUrl: mediaUrl(media, meta.slug, meta.hero),
			videoUrl: mediaUrl(media, meta.slug, meta.video),
			posterUrl: mediaUrl(media, meta.slug, meta.videoPoster)
		}))
		.sort(compareNewestFirst);
}

export interface HomeSections {
	/** The newest `kind: feature` article. */
	lead?: Article;
	/** Articles with `coming`, newest first, the lead excluded. */
	coming: Article[];
	/** Shipped features after the lead. */
	features: Article[];
	howTos: Article[];
	guides: Article[];
}

/**
 * Groups an already-sorted list for the home page; every article lands once.
 * Tutorials land nowhere: they are listed on `/tutorials` instead.
 */
export function homeSections(articles: Article[]): HomeSections {
	const newsletter = articles.filter((article) => article.kind !== 'tutorial');
	const lead = newsletter.find((article) => article.kind === 'feature');
	const rest = newsletter.filter((article) => article !== lead);
	return {
		lead,
		coming: rest.filter((article) => article.coming),
		features: rest.filter((article) => article.kind === 'feature' && !article.coming),
		howTos: rest.filter((article) => article.kind === 'how-to' && !article.coming),
		guides: rest.filter((article) => article.kind === 'guide' && !article.coming)
	};
}

/** The `kind: tutorial` articles by `order`, unordered ones last, ties by slug. */
export function tutorialList(articles: Article[]): Article[] {
	const at = (article: Article) => article.order ?? Number.POSITIVE_INFINITY;
	return articles
		.filter((article) => article.kind === 'tutorial')
		.sort((a, b) => at(a) - at(b) || a.slug.localeCompare(b.slug));
}

/** `2026-12-05` → `5 December 2026`, fixed to UTC so the build host's zone never shifts it. */
export function formatDate(iso: string): string {
	if (!iso) return '';
	return new Date(`${iso}T00:00:00Z`).toLocaleDateString('en-GB', {
		day: 'numeric',
		month: 'long',
		year: 'numeric',
		timeZone: 'UTC'
	});
}
