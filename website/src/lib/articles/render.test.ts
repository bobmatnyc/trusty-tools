import { describe, expect, it } from 'vitest';

import { parseMediaMap } from './media';
import { ArticleRenderError, renderArticleBody, type RenderContext } from './render';

const CTX: RenderContext = {
	slug: 'the-architect',
	linkable: new Set(['the-architect', 'intent-ledger']),
	known: new Set(['the-architect', 'intent-ledger', 'factory-mode']),
	media: parseMediaMap({}),
	preview: true
};

const render = (body: string, ctx: Partial<RenderContext> = {}) =>
	renderArticleBody(body, 'x.md', { ...CTX, ...ctx });

function problemsOf(run: () => unknown): string[] {
	try {
		run();
	} catch (error) {
		if (error instanceof ArticleRenderError) return error.problems;
		throw error;
	}
	throw new Error('expected an ArticleRenderError');
}

describe('bare-slug links', () => {
	it.each([
		['[x](intent-ledger)', '/articles/intent-ledger'],
		['[x](intent-ledger.md)', '/articles/intent-ledger'],
		['[x](intent-ledger.md#who-it-is-for)', '/articles/intent-ledger#who-it-is-for']
	])('rewrites %s to %s', (markdown, href) => {
		expect(render(markdown)).toContain(`<a href="${href}">x</a>`);
	});

	it('leaves absolute, root-relative and fragment links alone', () => {
		const html = render('[a](https://example.com) [b](/install) [c](#top)');
		expect(html).toContain('href="https://example.com"');
		expect(html).toContain('href="/install"');
		expect(html).toContain('href="#top"');
	});

	it('unwraps a link to an article this build does not render', () => {
		expect(render('See [the factory](factory-mode).')).toBe('<p>See the factory.</p>');
	});

	it('fails on a relative link that names no article', () => {
		expect(problemsOf(() => render('[x](nope) [y](../docs/a.md)'))).toEqual([
			'link `nope` names no article; use a bare slug or a full URL',
			'link `../docs/a.md` names no article; use a bare slug or a full URL'
		]);
	});
});

describe('media fallback', () => {
	it('renders an unmapped screenshot image as a placeholder captioned by its alt text', () => {
		const html = render('![The decisions list](S1.png)');
		expect(html).toContain('<figure class="article-placeholder">');
		expect(html).toContain(
			'<figcaption class="article-placeholder-caption">The decisions list</figcaption>'
		);
		expect(html).toContain('S1.png');
		expect(html).not.toContain('<img');
	});

	it('renders a mapped screenshot as an image from the map', () => {
		const media = parseMediaMap({ 'the-architect/S1.png': 'https://blob.example/S1.png' });
		const html = render('![The decisions list](S1.png)', { media });
		expect(html).toContain('<img src="https://blob.example/S1.png" alt="The decisions list">');
	});

	it('turns a [SCREENSHOT] marker paragraph into a placeholder, or the mapped image', () => {
		const marker = '[SCREENSHOT S2: S2-queue.png — The question queue]';
		expect(render(marker)).toContain(
			'<figcaption class="article-placeholder-caption">The question queue</figcaption>'
		);
		const media = parseMediaMap({ 'the-architect/S2-queue.png': 'https://blob.example/q.png' });
		expect(render(marker, { media })).toContain(
			'<img src="https://blob.example/q.png" alt="The question queue">'
		);
	});
});

describe('[CONFIRM] notes', () => {
	it('highlights a note in a preview, including one that quotes inline code', () => {
		const html = render('Run it. [CONFIRM: form of `tm fleet add`] Then go.');
		expect(html).toBe(
			'<p>Run it. <mark class="article-confirm">[CONFIRM: form of <code>tm fleet add</code>]</mark> Then go.</p>'
		);
	});

	it('marks two notes in one paragraph separately', () => {
		const html = render('[CONFIRM: a] and [CONFIRM: b]');
		expect(html.match(/<mark/g)).toHaveLength(2);
	});

	it('refuses to render a note in production', () => {
		expect(problemsOf(() => render('Text [CONFIRM: x]', { preview: false }))).toEqual([
			'a `[CONFIRM ...]` note would render in production; resolve it first'
		]);
	});
});

describe('body hardening', () => {
	it('fails on raw HTML and on an h1 in the body', () => {
		expect(problemsOf(() => render('# Title\n\n<div>x</div>'))).toEqual([
			'the body has an `# h1`; the title is the page h1, so start at `##`',
			'raw HTML is not allowed: `<div>x</div>`'
		]);
	});

	it('drops a tutorial-exit marker comment and still refuses other HTML', () => {
		const html = render('Text\n\n<!-- tutorial-exit: 1 -->\n```bash\nfalse\n```');
		expect(html).not.toContain('tutorial-exit');
		expect(html).toContain('false');
		expect(problemsOf(() => render('<!-- other -->'))).toEqual([
			'raw HTML is not allowed: `<!-- other -->`'
		]);
	});

	it('drops a tutorial-skip marker comment but refuses one with no reason', () => {
		const html = render(
			'Text\n\n<!-- tutorial-skip: hand-run on macOS, transcript below -->\n```bash\ntm run x\n```'
		);
		expect(html).not.toContain('tutorial-skip');
		expect(html).not.toContain('hand-run on macOS');
		expect(html).toContain('tm run x');
		expect(problemsOf(() => render('<!-- tutorial-skip: -->'))).toEqual([
			'raw HTML is not allowed: `<!-- tutorial-skip: -->`'
		]);
	});

	it('drops a tutorial-setup marker with its whole fence', () => {
		const html = render(
			[
				'Before',
				'',
				'<!-- tutorial-setup: sandbox stand-in -->',
				'```bash',
				'gh repo clone "$TUTORIAL_REPO" setup-only-command',
				'```',
				'',
				'On macOS:',
				'',
				'<!-- tutorial-exit: 1 -->',
				'<!-- tutorial-setup: stand-in with an exit -->',
				'```bash',
				'setup-with-exit-command',
				'```',
				'',
				'After',
				'',
				'```bash',
				'reader-command',
				'```'
			].join('\n')
		);
		expect(html).not.toContain('tutorial-setup');
		expect(html).not.toContain('sandbox stand-in');
		expect(html).not.toContain('setup-only-command');
		expect(html).not.toContain('setup-with-exit-command');
		expect(html).not.toContain('On macOS:');
		expect(html).toContain('Before');
		expect(html).toContain('After');
		expect(html).toContain('reader-command');
		expect(problemsOf(() => render('<!-- tutorial-setup: x -->\n\nprose'))).toEqual([
			'a `tutorial-setup` marker is not directly above a ```bash fence',
			'raw HTML is not allowed: `<!-- tutorial-setup: x -->`'
		]);
	});

	it('gives headings ids and renders GFM tables', () => {
		const html = render('## Why It Matters\n\n| a | b |\n| - | - |\n| 1 | 2 |');
		expect(html).toContain('<h2 id="why-it-matters">Why It Matters</h2>');
		expect(html).toContain('<table>');
	});
});
