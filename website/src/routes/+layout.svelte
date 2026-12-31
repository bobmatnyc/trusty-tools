<script lang="ts">
	import { dev } from '$app/env';
	import { afterNavigate } from '$app/navigation';
	import { page } from '$app/state';
	import { inject, pageview } from '@vercel/analytics';
	import '../app.css';
	import { watchDownloads } from '$lib/analytics/downloads';
	import SiteHeader from '$lib/components/SiteHeader.svelte';
	import SiteBackdrop from '$lib/components/SiteBackdrop.svelte';
	import SiteFooter from '$lib/components/SiteFooter.svelte';
	import { SITE_URL } from '$lib/site';

	let { children } = $props();

	/**
	 * Why: every route needs one canonical URL and a matching `og:url`, and
	 * setting both here — once — is what keeps a per-page `<svelte:head>` from
	 * having to repeat them (#8203). No page in this site sets either today.
	 * What: `SITE_URL` plus the current route's pathname, recomputed whenever
	 * `$page.url` changes so client-side navigation keeps it correct even
	 * though every route is prerendered.
	 * Test: `tests/build-smoke.test.ts`, "emits a canonical link and og:url
	 * pointing at trustytools.dev".
	 */
	const canonicalUrl = $derived(`${SITE_URL}${page.url.pathname}`);

	/**
	 * Why: the site publishes to Vercel and the deploy had no traffic signal at
	 * all. Web Analytics is the one Vercel provides without a cookie banner or a
	 * third-party origin — in `production` mode the script is served first-party
	 * from `/_vercel/insights/script.js`, so the self-contained property the
	 * build smoke test guards survives (`tests/build-smoke.test.ts`).
	 * What: loads the beacon through the framework-neutral `inject` and sends
	 * one pageview per navigation from `afterNavigate`, which fires on the first
	 * hydration and on every client-side navigation. `inject` returns early
	 * outside a browser, so prerendering emits no script tag.
	 *
	 * #14150: not `@vercel/analytics/sveltekit`. Its `injectAnalytics`
	 * subscribes to `$app/stores`, which SvelteKit 3 replaced with a stub that
	 * throws, and that throw stopped the whole client app. No published
	 * release of the package reads `$app/state` yet. The two `VITE_VERCEL_*`
	 * values are the ones that entry read; Vercel sets them at build time.
	 *
	 * `mode` picks WHICH script loads, not whether one loads. A dev server still
	 * gets a tag: `development` selects Vercel's debug script on
	 * `va.vercel-scripts.com`, which console-logs events and records nothing, and
	 * is the only third-party origin this package ever reaches for. Passing `dev`
	 * is therefore what keeps that origin out of the deployed bundle. Leaving
	 * `mode` at its default `auto` would instead infer the environment from
	 * `process.env.NODE_ENV` inside the browser bundle — do not.
	 * Test: `tests/build-smoke.test.ts`, "wires analytics to a first-party path,
	 * never the third-party debug script"; `tests/mobile-overflow.test.ts`,
	 * "navigates client-side and queues a pageview for each navigation".
	 */
	inject(
		{
			mode: dev ? 'development' : 'production',
			basePath: import.meta.env.VITE_VERCEL_OBSERVABILITY_BASEPATH,
			disableAutoTrack: true,
			framework: 'sveltekit'
		},
		import.meta.env.VITE_VERCEL_OBSERVABILITY_CLIENT_CONFIG
	);
	afterNavigate(({ to }) => {
		if (to?.route.id) pageview({ route: to.route.id, path: to.url.pathname });
	});

	// The root layout stays mounted across navigations, so this runs once.
	$effect(() => watchDownloads(document));
</script>

<svelte:head>
	<link rel="canonical" href={canonicalUrl} />
	<meta property="og:url" content={canonicalUrl} />
	<meta property="og:site_name" content="trustytools.dev" />
</svelte:head>

<!-- Keyboard users land here first; the target must be focusable, hence tabindex. -->
<a
	href="#main"
	class="sr-only rounded border-[1.5px] border-foundry-primary bg-foundry-card px-4 py-2 focus:not-sr-only focus:absolute focus:left-4 focus:top-4 focus:z-50"
>
	Skip to content
</a>

<!-- The docs reader is the one layout wider than the 68rem content column. -->
<SiteBackdrop column={page.route.id?.startsWith('/docs') ? '86rem' : '68rem'} />

<div class="flex min-h-screen flex-col">
	<SiteHeader />
	<main id="main" tabindex="-1" class="flex-1 focus:outline-none">
		{@render children()}
	</main>
	<SiteFooter />
</div>
