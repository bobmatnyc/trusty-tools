/**
 * Why: article bodies are plain CommonMark + GFM written in the writing repo,
 * where a link to another article is its bare slug (`[x](the-architect)` or
 * `[x](intent-ledger.md)`) and a screenshot is a bare filename whose file lives
 * in a Blob store. Rendered as-is, both would 404 on the site. Drafts also
 * carry `[CONFIRM ...]` notes the owner must see in a preview and nobody may
 * see in production.
 *
 * What: markdown → mdast (remark-parse + remark-gfm), one pass over the tree,
 * then mdast → hast (remark-rehype, raw HTML dropped) → heading ids → HTML.
 * The pass:
 *
 *   - rewrites a bare-slug link to `/articles/<slug>`; a link to an article this
 *     build does not render is unwrapped to its text, never left as a 404;
 *   - resolves a bare image filename through the media map, and renders a
 *     visible placeholder box (caption = alt text) when the map has no URL;
 *   - turns a `[SCREENSHOT Sn: file — caption]` paragraph into that image or
 *     placeholder;
 *   - wraps each `[CONFIRM ...]` note in `<mark class="article-confirm">` in a
 *     preview, and fails the build if one reaches a production render;
 *   - drops a tutorial-exit or tutorial-skip marker comment, and drops a
 *     tutorial-setup marker together with the ```bash fence it marks (and an
 *     `On macOS:`/`On Linux:` line just above it): a sandbox stand-in the reader
 *     never runs (#13251);
 *   - fails on raw HTML, an `# h1` in the body, or a relative link that names
 *     no article.
 *
 * Test: `render.test.ts`.
 */

import rehypeSlug from 'rehype-slug';
import rehypeStringify from 'rehype-stringify';
import remarkGfm from 'remark-gfm';
import remarkParse from 'remark-parse';
import remarkRehype from 'remark-rehype';
import { unified } from 'unified';

import { mediaUrl, type MediaMap } from './media';

/** The slice of mdast this pass touches; `@types/mdast` is not a direct dependency. */
interface MdNode {
	type: string;
	value?: string;
	url?: string;
	alt?: string | null;
	depth?: number;
	children?: MdNode[];
	data?: Record<string, unknown>;
}

interface HastText {
	type: 'text';
	value: string;
}
interface HastElement {
	type: 'element';
	tagName: string;
	properties: Record<string, unknown>;
	children: (HastElement | HastText)[];
}

export interface RenderContext {
	/** The article being rendered; media keys are `<slug>/<file>`. */
	slug: string;
	/** Slugs this build renders, so a link to one may point at it. */
	linkable: ReadonlySet<string>;
	/** Every article slug in the collection, rendered or not. */
	known: ReadonlySet<string>;
	media: MediaMap;
	/** True for preview and dev builds: `[CONFIRM ...]` notes are shown highlighted. */
	preview: boolean;
}

export class ArticleRenderError extends Error {
	constructor(
		readonly file: string,
		readonly problems: string[]
	) {
		super(`${file}: ${problems.join('; ')}`);
		this.name = 'ArticleRenderError';
	}
}

const SLUG_LINK = /^([a-z0-9][a-z0-9-]*?)(?:\.md)?(#[\w-]+)?$/;
const ABSOLUTE = /^(?:[a-z][a-z0-9+.-]*:|\/|#)/i;
const SCREENSHOT = /^\[SCREENSHOT\s+[^:\]]+:\s*(\S+)\s+[—–-]\s+([^\]]+)\]$/;
const CONFIRM_OPEN = '[CONFIRM';

const toHast = unified().use(remarkRehype).use(rehypeSlug);
const toHtml = unified().use(rehypeStringify);
const parser = unified().use(remarkParse).use(remarkGfm);

/** Renders one article body to HTML, or throws every problem found in it. */
export function renderArticleBody(body: string, file: string, ctx: RenderContext): string {
	const tree = parser.parse(body) as unknown as MdNode;
	const problems: string[] = [];
	transform(tree, ctx, problems);
	if (problems.length > 0) throw new ArticleRenderError(file, problems);
	const hast = toHast.runSync(tree as never);
	return toHtml.stringify(hast as never);
}

function textOf(node: MdNode): string {
	if (typeof node.value === 'string') return node.value;
	return (node.children ?? []).map(textOf).join('');
}

function element(
	tagName: string,
	className: string,
	children: (HastElement | HastText)[]
): HastElement {
	return { type: 'element', tagName, properties: { className: [className] }, children };
}

/** A block standing in for media the map has no URL for yet. */
export function placeholder(label: string, caption: string, file: string): MdNode {
	return {
		type: 'placeholder',
		children: [],
		data: {
			hName: 'figure',
			hProperties: { className: ['article-placeholder'] },
			hChildren: [
				element('span', 'article-placeholder-label', [{ type: 'text', value: label }]),
				element('figcaption', 'article-placeholder-caption', [{ type: 'text', value: caption }]),
				element('span', 'article-placeholder-file', [{ type: 'text', value: file }])
			]
		}
	};
}

function screenshot(file: string, caption: string, ctx: RenderContext): MdNode {
	const url = mediaUrl(ctx.media, ctx.slug, file);
	if (!url) return placeholder('Screenshot coming', caption, file);
	return {
		type: 'paragraph',
		data: { hName: 'figure', hProperties: { className: ['article-figure'] } },
		children: [{ type: 'image', url, alt: caption }]
	};
}

/** The HTML comments an article may carry: tutorial-runner expected-exit, skip and setup markers. */
const TUTORIAL_EXIT = /^<!--\s*tutorial-exit:\s*\d{1,3}(\s*,\s*\d{1,3})*\s*-->$/;
const TUTORIAL_SKIP = /^<!--\s*tutorial-skip:(?:(?!-->).)*\S(?:(?!-->).)*-->$/;
const TUTORIAL_SETUP = /^<!--\s*tutorial-setup:(?:(?!-->).)*\S(?:(?!-->).)*-->$/;
const PLATFORM_LINE = /^On (?:macOS|Linux):$/;

/**
 * #13251: drops the tutorial-setup marker at `index`, any tutorial-exit marker
 * beside it, the ```bash fence it marks, and an `On macOS:`/`On Linux:`
 * paragraph just above it. Returns the index the caller's loop resumes after,
 * or undefined (with a problem) when no ```bash fence follows the marker.
 * Test: `render.test.ts` "drops a tutorial-setup marker with its whole fence".
 */
function dropSetup(children: MdNode[], index: number, problems: string[]): number | undefined {
	let end = index + 1;
	while (children[end]?.type === 'html' && TUTORIAL_EXIT.test(children[end].value ?? '')) end++;
	const fence = children[end] as (MdNode & { lang?: string | null }) | undefined;
	if (fence?.type !== 'code' || fence.lang !== 'bash') {
		problems.push('a `tutorial-setup` marker is not directly above a ```bash fence');
		return undefined;
	}
	let start = index;
	const before = children[start - 1];
	if (before?.type === 'paragraph' && PLATFORM_LINE.test(textOf(before).trim())) start--;
	children.splice(start, end - start + 1);
	return start - 1;
}

function transform(node: MdNode, ctx: RenderContext, problems: string[]): void {
	const children = node.children;
	if (!children) return;

	for (let index = 0; index < children.length; index++) {
		const child = children[index];
		const value = child.value ?? '';
		if (child.type === 'html' && TUTORIAL_SETUP.test(value)) {
			const resume = dropSetup(children, index, problems);
			if (resume !== undefined) {
				index = resume;
				continue;
			}
		}
		if (child.type === 'html' && (TUTORIAL_EXIT.test(value) || TUTORIAL_SKIP.test(value))) {
			// #13251: a runner marker for scripts/tutorial_sandbox.py; the page shows nothing.
			children.splice(index, 1);
			index--;
			continue;
		}
		if (child.type === 'html') problems.push(`raw HTML is not allowed: \`${child.value}\``);
		if (child.type === 'heading' && child.depth === 1) {
			problems.push('the body has an `# h1`; the title is the page h1, so start at `##`');
		}

		if (child.type === 'paragraph') {
			const replacement = blockMedia(child, ctx);
			if (replacement) {
				children[index] = replacement;
				continue;
			}
		}
		if (child.type === 'link' && child.url && !ABSOLUTE.test(child.url)) {
			const match = SLUG_LINK.exec(child.url);
			if (!match || !ctx.known.has(match[1])) {
				problems.push(`link \`${child.url}\` names no article; use a bare slug or a full URL`);
			} else if (ctx.linkable.has(match[1])) {
				child.url = `/articles/${match[1]}${match[2] ?? ''}`;
			} else {
				// The target is not rendered in this build (a draft in production).
				children.splice(index, 1, ...(child.children ?? []));
				index--;
				continue;
			}
		}
		if (child.type === 'image' && child.url && !ABSOLUTE.test(child.url)) {
			const url = mediaUrl(ctx.media, ctx.slug, child.url);
			if (url) child.url = url;
			else children[index] = placeholder('Screenshot coming', child.alt ?? '', child.url);
			continue;
		}
		transform(child, ctx, problems);
	}

	if (['paragraph', 'heading', 'tableCell'].includes(node.type)) {
		node.children = markConfirms(children, ctx, problems);
	}
}

/** A paragraph that is only a screenshot marker, or only one image. */
function blockMedia(paragraph: MdNode, ctx: RenderContext): MdNode | undefined {
	const kids = (paragraph.children ?? []).filter(
		(kid) => !(kid.type === 'text' && kid.value?.trim() === '')
	);
	const marker = SCREENSHOT.exec(textOf(paragraph).trim());
	if (marker) return screenshot(marker[1], marker[2].trim(), ctx);
	if (kids.length === 1 && kids[0].type === 'image' && kids[0].url && !ABSOLUTE.test(kids[0].url)) {
		return screenshot(kids[0].url, kids[0].alt ?? '', ctx);
	}
	return undefined;
}

/**
 * Wraps each `[CONFIRM ...]` run in a `<mark>`. The note may span several
 * phrasing nodes (it often quotes inline code), so the closing `]` is found by
 * bracket depth across the text nodes that follow.
 */
function markConfirms(nodes: MdNode[], ctx: RenderContext, problems: string[]): MdNode[] {
	const at = nodes.findIndex((n) => n.type === 'text' && n.value?.includes(CONFIRM_OPEN));
	if (at === -1) return nodes;
	const first = nodes[at];
	const start = (first.value ?? '').indexOf(CONFIRM_OPEN);

	let depth = 0;
	let endNode = -1;
	let endOffset = -1;
	scan: for (let j = at; j < nodes.length; j++) {
		const value = nodes[j].type === 'text' ? (nodes[j].value ?? '') : '';
		for (let k = j === at ? start : 0; k < value.length; k++) {
			if (value[k] === '[') depth++;
			if (value[k] === ']' && --depth === 0) {
				endNode = j;
				endOffset = k;
				break scan;
			}
		}
	}
	if (endNode === -1) {
		problems.push('a `[CONFIRM` note has no closing `]`');
		return nodes;
	}
	if (!ctx.preview) {
		problems.push('a `[CONFIRM ...]` note would render in production; resolve it first');
	}

	const text = (value: string): MdNode[] => (value ? [{ type: 'text', value }] : []);
	const firstValue = first.value ?? '';
	const lastValue = nodes[endNode].value ?? '';
	const inside =
		endNode === at
			? text(firstValue.slice(start, endOffset + 1))
			: [
					...text(firstValue.slice(start)),
					...nodes.slice(at + 1, endNode),
					...text(lastValue.slice(0, endOffset + 1))
				];
	const mark: MdNode = {
		type: 'confirmNote',
		data: { hName: 'mark', hProperties: { className: ['article-confirm'] } },
		children: inside
	};
	const rest = markConfirms(
		[...text(lastValue.slice(endOffset + 1)), ...nodes.slice(endNode + 1)],
		ctx,
		problems
	);
	return [...nodes.slice(0, at), ...text(firstValue.slice(0, start)), mark, ...rest];
}
