/**
 * Why: newsletter articles (`src/content/articles/<slug>.md`) open with a flat
 * `key: value` front-matter block, and the site carries no YAML dependency.
 * The block is flat by agreement with the writer, so a small reader that
 * rejects anything it does not understand is safer than a general parser that
 * accepts a typo silently.
 *
 * What: `splitFrontMatter` cuts the `---` block off the body and reads each
 * line as `key: value` (optionally double- or single-quoted). `parseArticleMeta`
 * validates the fields against the agreed schema and returns every problem at
 * once, so one build run lists them all.
 *
 * Test: `frontmatter.test.ts`.
 */

export const KINDS = ['feature', 'how-to', 'guide', 'tutorial'] as const;
export const STATUSES = ['draft', 'ready'] as const;

export type ArticleKind = (typeof KINDS)[number];
export type ArticleStatus = (typeof STATUSES)[number];

export interface ArticleMeta {
	title: string;
	slug: string;
	/** ISO `YYYY-MM-DD`, or `''` while the owner has not set it. */
	date: string;
	summary: string;
	kind: ArticleKind;
	status: ArticleStatus;
	/** Release the feature is coming with, e.g. `2.0.0`; `''` when shipped. */
	coming: string;
	hero: string;
	heroAlt: string;
	video: string;
	videoPoster: string;
	author: string;
	/** Position in the `/tutorials` list; `undefined` when unset. */
	order?: number;
}

const REQUIRED = ['title', 'slug', 'summary', 'kind', 'status'] as const;
const OPTIONAL = [
	'date',
	'coming',
	'hero',
	'hero_alt',
	'video',
	'video_poster',
	'author',
	'order'
] as const;
const KNOWN = new Set<string>([...REQUIRED, ...OPTIONAL]);
const ISO_DATE = /^\d{4}-\d{2}-\d{2}$/;
const ORDER = /^\d+$/;

/** Thrown with every problem in one article's front matter. */
export class FrontMatterError extends Error {
	constructor(
		readonly file: string,
		readonly problems: string[]
	) {
		super(`${file}: ${problems.join('; ')}`);
		this.name = 'FrontMatterError';
	}
}

/** Strips one layer of matching quotes; a double-quoted value honours `\"` and `\\`. */
function unquote(value: string): string {
	if (value.length >= 2 && value.startsWith('"') && value.endsWith('"')) {
		return value.slice(1, -1).replace(/\\(["\\])/g, '$1');
	}
	if (value.length >= 2 && value.startsWith("'") && value.endsWith("'")) {
		return value.slice(1, -1).replace(/''/g, "'");
	}
	return value;
}

/**
 * Splits `---\n<fields>\n---\n<body>`. A file with no opening `---` line, no
 * closing one, a line that is not `key: value`, or a repeated key fails.
 */
export function splitFrontMatter(
	raw: string,
	file: string
): { fields: Record<string, string>; body: string } {
	const lines = raw.replace(/\r\n/g, '\n').split('\n');
	if (lines[0] !== '---')
		throw new FrontMatterError(file, ['no front matter: line 1 is not `---`']);
	const close = lines.indexOf('---', 1);
	if (close === -1) throw new FrontMatterError(file, ['front matter has no closing `---`']);

	const fields: Record<string, string> = {};
	const problems: string[] = [];
	lines.slice(1, close).forEach((line, index) => {
		if (line.trim() === '' || line.trimStart().startsWith('#')) return;
		const match = /^([a-z_]+):(?:\s+(.*))?$/.exec(line);
		if (!match) {
			problems.push(`line ${index + 2} is not \`key: value\``);
			return;
		}
		const [, key, value = ''] = match;
		if (key in fields) problems.push(`\`${key}\` is set twice`);
		fields[key] = unquote(value.trim());
	});
	if (problems.length > 0) throw new FrontMatterError(file, problems);

	return { fields, body: lines.slice(close + 1).join('\n') };
}

/**
 * Validates the fields. `expectedSlug` is the filename stem; the `slug` field
 * must equal it so a URL never disagrees with the file that serves it.
 */
export function parseArticleMeta(
	fields: Record<string, string>,
	file: string,
	expectedSlug: string
): ArticleMeta {
	const problems: string[] = [];
	for (const key of REQUIRED) {
		if (!fields[key]) problems.push(`\`${key}\` is missing or empty`);
	}
	for (const key of Object.keys(fields)) {
		if (!KNOWN.has(key)) problems.push(`unknown field \`${key}\``);
	}
	const kind = fields.kind ?? '';
	if (kind && !(KINDS as readonly string[]).includes(kind)) {
		problems.push(`kind \`${kind}\` is not one of ${KINDS.join(' | ')}`);
	}
	const status = fields.status ?? '';
	if (status && !(STATUSES as readonly string[]).includes(status)) {
		problems.push(`status \`${status}\` is not one of ${STATUSES.join(' | ')}`);
	}
	if (fields.slug && fields.slug !== expectedSlug) {
		problems.push(`slug \`${fields.slug}\` does not match the filename \`${expectedSlug}.md\``);
	}
	if (fields.date && !ISO_DATE.test(fields.date)) {
		problems.push(`date \`${fields.date}\` is not YYYY-MM-DD`);
	}
	if (fields.order && !ORDER.test(fields.order)) {
		problems.push(`order \`${fields.order}\` is not a whole number`);
	}
	if (fields.hero && !fields.hero_alt) problems.push('`hero` is set but `hero_alt` is empty');
	if (problems.length > 0) throw new FrontMatterError(file, problems);

	return {
		title: fields.title,
		slug: fields.slug,
		date: fields.date ?? '',
		summary: fields.summary,
		kind: kind as ArticleKind,
		status: status as ArticleStatus,
		coming: fields.coming ?? '',
		hero: fields.hero ?? '',
		heroAlt: fields.hero_alt ?? '',
		video: fields.video ?? '',
		videoPoster: fields.video_poster ?? '',
		author: fields.author ?? '',
		order: fields.order ? Number(fields.order) : undefined
	};
}
