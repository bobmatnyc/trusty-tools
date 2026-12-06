<script lang="ts">
	import { page } from '$app/state';
	import ThemeToggle from './ThemeToggle.svelte';
	import { currentNavHref, GITHUB_URL, NAV_LINKS } from '$lib/site';

	// `aria-current="page"` is the only nav-state carrier a screen reader gets;
	// the rust underline below is the visual half of the same signal.
	const current = $derived(currentNavHref(page.url.pathname));
	const isCurrent = (href: string) => href === current;

	// The phone menu is a native `<details>`; a client-side navigation keeps the
	// header mounted, so a link click closes it by hand.
	let menuOpen = $state(false);

	const LINK_BASE =
		'whitespace-nowrap rounded-sm font-mono text-xs uppercase tracking-wider transition-colors';
	const linkTone = (href: string) =>
		isCurrent(href)
			? 'text-foundry-primary underline decoration-2 underline-offset-[6px]'
			: 'text-foundry-secondary hover:text-foundry-text';
</script>

<header
	class="sticky top-0 z-20 border-b border-foundry-border bg-foundry-bg/95 backdrop-blur supports-[backdrop-filter]:bg-foundry-bg/80"
>
	<!-- #12729: one row at every width. Six nav links do not fit beside the
	     wordmark and toggle below `md`, so there they fold into a `<details>`
	     menu (the docs sidebar's pattern: works before hydration, no focus
	     trap). From `md` the nav is inline and `flex-nowrap`; `md`–`lg` uses
	     tighter type and padding so 768px fits, and `lg` up is the desktop
	     styling. -->
	<div
		class="mx-auto flex max-w-content flex-nowrap items-center gap-x-2 px-4 py-3 sm:gap-x-3 sm:px-6 lg:gap-x-4"
	>
		<a href="/" class="flex shrink-0 items-center gap-2 rounded-sm">
			<!-- Four-plate Foundry mark, recoloured from tokens. #7590 moved
			     static/favicon.svg to the shared robot mark every trusty-* page now
			     carries, so the two are deliberately no longer the same drawing:
			     the tab identifies the suite, this identifies the site. -->
			<svg viewBox="0 0 32 32" aria-hidden="true" class="h-6 w-6 shrink-0">
				<rect x="0" y="0" width="14" height="14" class="fill-foundry-primary" />
				<rect x="18" y="0" width="14" height="14" class="fill-foundry-primary/35" />
				<rect x="0" y="18" width="14" height="14" class="fill-foundry-primary/35" />
				<rect x="18" y="18" width="14" height="14" class="fill-foundry-primary" />
			</svg>
			<span class="font-display text-lg font-bold tracking-tight">trusty-tools</span>
		</a>

		<nav aria-label="Main" class="ml-auto hidden flex-nowrap items-center gap-0.5 md:flex lg:gap-2">
			{#each NAV_LINKS as link (link.href)}
				<a
					href={link.href}
					aria-current={isCurrent(link.href) ? 'page' : undefined}
					class="{LINK_BASE} px-1.5 py-1 lg:px-2 lg:text-sm {linkTone(link.href)}"
				>
					{link.label}
				</a>
			{/each}
			<a
				href={GITHUB_URL}
				rel="noreferrer noopener"
				class="{LINK_BASE} px-1.5 py-1 text-foundry-secondary hover:text-foundry-text lg:px-2 lg:text-sm"
			>
				GitHub
			</a>
		</nav>

		<details class="relative ml-auto md:hidden" bind:open={menuOpen}>
			<!-- An icon, not the word: at 320px the wordmark, a text label and the
			     toggle do not fit one row. -->
			<summary
				class="flex cursor-pointer list-none items-center rounded-sm p-1.5 text-foundry-secondary hover:text-foundry-text [&::-webkit-details-marker]:hidden"
			>
				<svg viewBox="0 0 20 20" aria-hidden="true" class="h-5 w-5">
					<path d="M3 5h14M3 10h14M3 15h14" stroke="currentColor" stroke-width="1.75" />
				</svg>
				<span class="sr-only">Menu</span>
			</summary>
			<nav
				aria-label="Main"
				class="absolute right-0 top-full mt-3 flex w-56 flex-col rounded border-[1.5px] border-foundry-border bg-foundry-card p-2 shadow-lg"
			>
				{#each NAV_LINKS as link (link.href)}
					<a
						href={link.href}
						aria-current={isCurrent(link.href) ? 'page' : undefined}
						onclick={() => (menuOpen = false)}
						class="{LINK_BASE} px-2 py-2 {linkTone(link.href)}"
					>
						{link.label}
					</a>
				{/each}
				<a
					href={GITHUB_URL}
					rel="noreferrer noopener"
					onclick={() => (menuOpen = false)}
					class="{LINK_BASE} px-2 py-2 text-foundry-secondary hover:text-foundry-text"
				>
					GitHub
				</a>
			</nav>
		</details>

		<div class="shrink-0">
			<ThemeToggle />
		</div>
	</div>
</header>
