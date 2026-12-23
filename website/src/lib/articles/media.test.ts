import { describe, expect, it } from 'vitest';

import { mediaUrl, parseMediaMap } from './media';

describe('media map', () => {
	it('starts empty, and an empty map resolves nothing', () => {
		const map = parseMediaMap({});
		expect(mediaUrl(map, 'the-architect', 'S1.png')).toBeUndefined();
	});

	it('resolves a filename by `<slug>/<file>`, never across slugs', () => {
		const map = parseMediaMap({ 'the-architect/S1.png': 'https://blob.example/S1.png' });
		expect(mediaUrl(map, 'the-architect', 'S1.png')).toBe('https://blob.example/S1.png');
		expect(mediaUrl(map, 'factory-mode', 'S1.png')).toBeUndefined();
		expect(mediaUrl(map, 'the-architect', '')).toBeUndefined();
	});

	it('rejects a non-object, a bad key, and a non-https value', () => {
		expect(() => parseMediaMap([])).toThrow(/expected a JSON object/);
		expect(() => parseMediaMap({ 'S1.png': 'https://x/y' })).toThrow(/is not `<slug>\/<filename>`/);
		expect(() => parseMediaMap({ 'a/S1.png': 'http://x/y' })).toThrow(
			/does not map to an https URL/
		);
	});
});
