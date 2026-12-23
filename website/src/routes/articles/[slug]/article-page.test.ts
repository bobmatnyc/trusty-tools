import { afterEach, describe, expect, it } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';

import type { Article } from '$lib/articles/articles';
import ArticlePage from './+page.svelte';

/**
 * Why: every real article is `ready`, so the build smoke test only reaches the
 * page's ready branch. The draft branch (`<meta name="robots"
 * content="noindex">`) keeps previews of a draft out of search indexes and is
 * pinned here on a fixture, so it stays proven with no draft in the collection.
 * What: mounts the article page for a draft and a ready fixture and reads the
 * robots meta tag out of `document.head`.
 * Test: this file.
 */

const BASE: Article = {
	title: 'T',
	slug: 'fixture',
	date: '',
	summary: 'S',
	kind: 'feature',
	status: 'draft',
	coming: '',
	hero: '',
	heroAlt: '',
	video: '',
	videoPoster: '',
	author: '',
	html: '<p>Body</p>'
};

let mounted: Record<string, unknown> | undefined;

function robotsAfterMount(status: Article['status']): string | null | undefined {
	const target = document.createElement('div');
	document.body.appendChild(target);
	mounted = mount(ArticlePage, {
		target,
		props: { data: { article: { ...BASE, status } } } as never
	});
	flushSync();
	return document.head.querySelector('meta[name="robots"]')?.getAttribute('content');
}

afterEach(() => {
	if (mounted) unmount(mounted);
	mounted = undefined;
	document.body.innerHTML = '';
});

describe('article page robots meta', () => {
	it('marks a draft noindex', () => {
		expect(robotsAfterMount('draft')).toBe('noindex');
	});

	it('emits no robots meta for a ready article', () => {
		expect(robotsAfterMount('ready')).toBeUndefined();
	});
});
