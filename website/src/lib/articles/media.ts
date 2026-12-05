/**
 * Why: article media lives in a public Vercel Blob store, not in this
 * repository (owner ruling). Articles name bare filenames; one JSON file maps
 * each `<slug>/<filename>` to its public URL, and it fills as uploads land.
 * What: validates that map (keys `<slug>/<file>`, values `https://` URLs) and
 * looks a filename up in it. A filename with no entry yields `undefined`, and
 * each caller picks its own fallback: no hero, a "video coming" box, or a
 * screenshot placeholder.
 * Test: `media.test.ts`.
 */

export type MediaMap = ReadonlyMap<string, string>;

const KEY = /^[a-z0-9][a-z0-9-]*\/[^/\s]+$/;

/** Parses the `media-urls.json` object, failing on a bad key or a non-https URL. */
export function parseMediaMap(json: unknown, file = 'media-urls.json'): MediaMap {
	if (json === null || typeof json !== 'object' || Array.isArray(json)) {
		throw new Error(`${file}: expected a JSON object of "<slug>/<file>": "<url>"`);
	}
	const problems: string[] = [];
	const map = new Map<string, string>();
	for (const [key, value] of Object.entries(json as Record<string, unknown>)) {
		if (!KEY.test(key)) problems.push(`key \`${key}\` is not \`<slug>/<filename>\``);
		if (typeof value !== 'string' || !/^https:\/\/[^\s]+$/.test(value)) {
			problems.push(`\`${key}\` does not map to an https URL`);
			continue;
		}
		map.set(key, value);
	}
	if (problems.length > 0) throw new Error(`${file}: ${problems.join('; ')}`);
	return map;
}

/** The public URL for `file` in `slug`'s media, or `undefined` when none is mapped. */
export function mediaUrl(map: MediaMap, slug: string, file: string): string | undefined {
	if (!file) return undefined;
	return map.get(`${slug}/${file}`);
}
