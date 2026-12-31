import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { mount, unmount } from 'svelte';
import { describe, expect, it } from 'vitest';
import SiteBackdrop from './SiteBackdrop.svelte';

const read = (path: string) => readFileSync(resolve(process.cwd(), path), 'utf8');
const css = read('src/app.css');
const component = read('src/lib/components/SiteBackdrop.svelte');

type Rgb = number[];

function token(block: ':root' | '.dark', name: string): Rgb {
	const body = css.slice(css.indexOf(`${block} {`));
	const found = new RegExp(`--color-${name}: (\\d+) (\\d+) (\\d+);`).exec(body);
	if (!found) throw new Error(`missing --color-${name} in ${block}`);
	return found.slice(1).map(Number);
}

function luminance(rgb: Rgb): number {
	const [r, g, b] = rgb.map((v) => {
		const c = v / 255;
		return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
	});
	return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function ratio(a: Rgb, b: Rgb): number {
	const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
	return (hi + 0.05) / (lo + 0.05);
}

describe('SiteBackdrop', () => {
	it('is decorative: aria-hidden with an empty alt', () => {
		const target = document.createElement('div');
		const app = mount(SiteBackdrop, { target });
		expect(target.querySelector('.site-backdrop')?.getAttribute('aria-hidden')).toBe('true');
		expect(target.querySelector('img')?.getAttribute('alt')).toBe('');
		unmount(app);
	});

	it('keeps body text and links at 4.5:1 over the worst pixel in both themes', () => {
		const [light, dark] = [...component.matchAll(/^\s*opacity: ([\d.]+);/gm)].map((m) =>
			Number(m[1])
		);
		const underText = Number(/--under-text: ([\d.]+);/.exec(component)?.[1]);
		// Worst case: a black pixel under dark text, a white one under light text.
		for (const [block, alpha, pixel] of [
			[':root', light * underText, 0],
			['.dark', dark, 255]
		] as const) {
			const ground = token(block, 'content-bg').map((v) => v * (1 - alpha) + pixel * alpha);
			for (const name of ['text-primary', 'text-secondary', 'primary', 'primary-hover']) {
				expect(ratio(token(block, name), ground), `${block} ${name}`).toBeGreaterThanOrEqual(4.5);
			}
		}
	});

	it('shades the column width the page asks for', () => {
		const target = document.createElement('div');
		const app = mount(SiteBackdrop, { target, props: { column: '86rem' } });
		const el = target.querySelector<HTMLElement>('.site-backdrop');
		expect(el?.style.getPropertyValue('--column')).toBe('86rem');
		unmount(app);
	});
});
