import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';

import CopyButton from '$lib/components/CopyButton.svelte';
import { CONSENT_KEY } from './consent';
import { describeDownload, watchDownloads } from './downloads';

/**
 * Why: a download count is wrong in ways nobody sees — a click counted twice,
 * a click counted against the reader's refusal, or a query string sent along.
 * What: a real document listener with `gtag` replaced by a spy. The real
 * browser, router and built pages are covered in `tests/mobile-overflow.test.ts`.
 * Test: this file.
 */

const ZIP = '/downloads/architect-communication-0.1.0.zip';
const RELEASES = 'https://github.com/bobmatnyc/trusty-tools/releases';
const ASSET = `${RELEASES}/download/trusty-code-v0.8.4/trusty-code-0.8.4-aarch64-apple-darwin.tar.gz`;

const gtag = vi.fn();
let stop: () => void;

/** Shows `html` as the page, the way a client-side navigation replaces it. */
function show(path: string, html: string): void {
	history.pushState({}, '', path);
	document.body.innerHTML = html;
}

function press(selector: string, type = 'click', init: MouseEventInit = {}): void {
	const event = new MouseEvent(type, { bubbles: true, cancelable: true, ...init });
	document.querySelector(selector)!.dispatchEvent(event);
}

function setNavigator(name: string, value: unknown): void {
	Object.defineProperty(navigator, name, { value, configurable: true });
}

beforeEach(() => {
	gtag.mockClear();
	vi.stubGlobal('gtag', gtag);
	localStorage.clear();
	stop = watchDownloads(document);
	// jsdom cannot navigate; this also stands in for SvelteKit's router, which
	// prevents the default on a same-origin link before loading the file itself.
	document.body.onclick = (event) => event.preventDefault();
});

afterEach(() => {
	stop();
	document.body.onclick = null;
	document.body.innerHTML = '';
	Reflect.deleteProperty(navigator, 'globalPrivacyControl');
	Reflect.deleteProperty(navigator, 'doNotTrack');
	vi.restoreAllMocks();
	vi.unstubAllGlobals();
});

describe('one event per click', () => {
	it('counts each click once across a client-side navigation', () => {
		show('/articles/one', `<a href="${ZIP}">Get it</a>`);
		press('a');
		expect(gtag).toHaveBeenCalledTimes(1);

		show('/install', '<h1>Install</h1>');
		expect(gtag, 'a page visit is not a download').toHaveBeenCalledTimes(1);

		show('/articles/two', `<a href="${ASSET}"><span>Get it</span></a>`);
		press('a span');
		expect(gtag).toHaveBeenCalledTimes(2);
		expect(gtag.mock.calls.map(([, , fields]) => fields.source_page)).toEqual([
			'/articles/one',
			'/articles/two'
		]);
	});

	it('counts modified and middle clicks, and not the right button', () => {
		show('/', `<a href="${ZIP}">Get it</a>`);
		press('a', 'click', { metaKey: true });
		press('a', 'click', { ctrlKey: true });
		press('a', 'auxclick', { button: 1 });
		expect(gtag).toHaveBeenCalledTimes(3);
		press('a', 'auxclick', { button: 2 });
		expect(gtag).toHaveBeenCalledTimes(3);
	});

	it('stops when told to', () => {
		show('/', `<a href="${ZIP}">Get it</a>`);
		stop();
		press('a');
		expect(gtag).not.toHaveBeenCalled();
	});
});

describe('consent', () => {
	const refusals: [string, () => void][] = [
		['Global Privacy Control', () => setNavigator('globalPrivacyControl', true)],
		['Do Not Track', () => setNavigator('doNotTrack', '1')],
		['a stored no', () => localStorage.setItem(CONSENT_KEY, 'denied')],
		[
			'unreadable storage',
			() =>
				vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
					throw new DOMException('blocked');
				})
		]
	];

	it.each(refusals)('sends nothing on %s', (_, refuse) => {
		show('/', `<a href="${ZIP}">Get it</a>`);
		press('a');
		expect(gtag, 'the same click counts without a refusal').toHaveBeenCalledTimes(1);
		refuse();
		press('a');
		expect(gtag).toHaveBeenCalledTimes(1);
	});
});

describe('what is not a download', () => {
	it('ignores a copy-command click', () => {
		history.pushState({}, '', '/install');
		document.body.innerHTML = `<a href="${ZIP}">Get it</a><div id="copy"></div>`;
		const props = { text: 'tctl install trusty-mpm', label: 'Copy' };
		const button = mount(CopyButton, { target: document.querySelector('#copy')!, props });
		flushSync();
		press('#copy button');
		expect(gtag).not.toHaveBeenCalled();
		press('a');
		expect(gtag, 'the listener was running').toHaveBeenCalledTimes(1);
		unmount(button);
	});

	it.each([
		'/install',
		'/downloads/',
		'#install',
		RELEASES,
		`${RELEASES}/tag/trusty-mpm-v2.0.0`,
		`${ASSET}.sha256`,
		'https://github.com/other/repo/releases/download/v1.0.0/tool.zip',
		'https://example.com/downloads/tool-1.0.0.zip',
		'https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh',
		'mailto:someone@example.com'
	])('ignores %s', (href) => {
		expect(describeDownload(href, 'https://trustytools.dev')).toBeNull();
		show('/', `<a id="plain" href="${href}">x</a><a id="real" href="${ZIP}">x</a>`);
		press('#plain');
		expect(gtag).not.toHaveBeenCalled();
		press('#real');
		expect(gtag, 'the listener was running').toHaveBeenCalledTimes(1);
	});
});

describe('fields', () => {
	it.each([
		[
			ZIP,
			{
				download_file: 'architect-communication-0.1.0.zip',
				tool: 'architect-communication',
				version: '0.1.0'
			}
		],
		[
			ASSET,
			{
				download_file: 'trusty-code-0.8.4-aarch64-apple-darwin.tar.gz',
				tool: 'trusty-code',
				version: '0.8.4',
				platform: 'aarch64-apple-darwin'
			}
		],
		[
			`${RELEASES}/download/trusty-search-v1.2.0-rc.1/trusty-search-1.2.0-rc.1-x86_64-linux-al2023.tar.gz`,
			{
				download_file: 'trusty-search-1.2.0-rc.1-x86_64-linux-al2023.tar.gz',
				tool: 'trusty-search',
				version: '1.2.0-rc.1',
				platform: 'x86_64-linux-al2023'
			}
		],
		[
			`${RELEASES}/download/trusty-review-v0.3.6/trusty-review-aarch64-apple-darwin.tar.gz`,
			{
				download_file: 'trusty-review-aarch64-apple-darwin.tar.gz',
				tool: 'trusty-review',
				version: '0.3.6',
				platform: 'aarch64-apple-darwin'
			}
		],
		[`${RELEASES}/latest/download/notes.txt`, { download_file: 'notes.txt' }]
	])('reads %s', (href, expected) => {
		expect(describeDownload(href, 'https://trustytools.dev')).toEqual(expected);
	});

	it('sends the file, page and link text, and no query string or fragment', () => {
		vi.spyOn(document, 'referrer', 'get').mockReturnValue('https://ref.example/a?token=SECRET');
		show('/articles/one?email=SECRET#SECRET', `<a href="${ZIP}?key=SECRET#SECRET">Get\n  it</a>`);
		press('a');
		expect(gtag.mock.calls).toEqual([
			[
				'event',
				'tool_download',
				{
					download_file: 'architect-communication-0.1.0.zip',
					tool: 'architect-communication',
					version: '0.1.0',
					source_page: '/articles/one',
					cta: 'Get it',
					page_location: `${location.origin}/articles/one`,
					page_referrer: 'https://ref.example/a'
				}
			]
		]);
		expect(JSON.stringify(gtag.mock.calls)).not.toContain('SECRET');
	});
});
