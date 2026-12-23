import { afterEach, describe, expect, it } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';

import type { Article } from '$lib/articles/articles';
import ArticleMedia from './ArticleMedia.svelte';

/**
 * Why: no real article names a video since the owner ruled out film footage
 * (D28), so the build smoke test cannot reach the video branches. The generic
 * support stays, so it is pinned here on a fixture.
 * What: mounts `ArticleMedia` for three fixture articles and reads the DOM.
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
	author: 'Ada Example',
	html: ''
};

let mounted: Record<string, unknown> | undefined;
let target: HTMLElement;

function render(article: Partial<Article>): HTMLElement {
	target = document.createElement('div');
	document.body.appendChild(target);
	mounted = mount(ArticleMedia, { target, props: { article: { ...BASE, ...article } } });
	flushSync();
	return target;
}

afterEach(() => {
	if (mounted) unmount(mounted);
	target?.remove();
	mounted = undefined;
});

describe('ArticleMedia', () => {
	it('shows a "Video coming" box for a named video with no mapped URL', () => {
		const dom = render({ video: 'film.mp4' });
		expect(dom.querySelector('.article-placeholder')?.textContent).toContain('Video coming');
		expect(dom.querySelector('video')).toBeNull();
	});

	it('renders a mapped video with controls, metadata preload and its poster', () => {
		const dom = render({
			video: 'film.mp4',
			videoUrl: 'https://blob.example/film.mp4',
			posterUrl: 'https://blob.example/p.jpg'
		});
		const video = dom.querySelector('video')!;
		expect(video.getAttribute('src')).toBe('https://blob.example/film.mp4');
		expect(video.hasAttribute('controls')).toBe(true);
		expect(video.getAttribute('preload')).toBe('metadata');
		expect(video.getAttribute('poster')).toBe('https://blob.example/p.jpg');
	});

	it('renders the mapped hero with its alt text and no video box when no video is named', () => {
		const dom = render({ hero: 'h.png', heroAlt: 'Alt', heroUrl: 'https://blob.example/h.png' });
		expect(dom.querySelector('img')?.getAttribute('alt')).toBe('Alt');
		expect(dom.querySelector('.article-placeholder')).toBeNull();
	});
});
