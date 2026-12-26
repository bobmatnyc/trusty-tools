<script lang="ts">
	import {
		CRATE_GROUPS,
		FACTS,
		FLAGSHIPS,
		GITHUB_URL,
		INSTALL_OPTIONS,
		MPM_DEFINITION_HREF,
		STABLE_SET
	} from '$lib/site';
	import NewsletterHome from '$lib/components/NewsletterHome.svelte';

	let { data } = $props();

	/**
	 * The strip is keyed by crate name rather than zipped by index so the card
	 * loop cannot silently pair a crate with another crate's release. Every
	 * RELEASED flagship always has one: `$lib/changelog/site` fails the build
	 * otherwise. The `{#if}` below is for the other kind — a flagship with no
	 * release yet (`Tool.released`), whose card carries no strip.
	 */
	const strips = $derived(new Map(data.strips.map((strip) => [strip.name, strip])));

	const description =
		'trusty-tools is one Cargo workspace for the trusty-* ecosystem: six flagship tools for hybrid code search, a memory palace, multi-agent orchestration, code review, a coding harness, and an assistant core in development.';
</script>

<svelte:head>
	<title>trusty-tools — Rust tooling for AI-assisted development</title>
	<meta name="description" content={description} />
</svelte:head>

<!-- INTRO — compact, so the newsletter below is on the first screen and
     install stays one click away. -->
<section class="border-b border-foundry-border">
	<div class="mx-auto max-w-content px-4 py-10 sm:px-6 sm:py-14">
		<p class="eyebrow">Rust workspace · MIT</p>
		<h1
			class="mt-3 max-w-3xl font-display text-3xl font-bold leading-tight tracking-tight sm:text-4xl md:text-5xl"
		>
			Tooling for AI-assisted development, in
			<span class="text-foundry-primary">one workspace</span>.
		</h1>
		<p class="mt-4 max-w-2xl text-foundry-secondary">
			{description}
		</p>

		<div class="mt-6 flex flex-wrap gap-3">
			<a href="#install" class="btn btn-primary">Install</a>
			<a href="/install" class="btn btn-secondary">Install walkthrough</a>
			<a href={GITHUB_URL} rel="noreferrer noopener" class="btn btn-secondary">View on GitHub</a>
		</div>
	</div>
</section>

<!-- NEWSLETTER — lead feature, Coming, Features, How-tos, Guides. -->
<NewsletterHome sections={data.articles} />

<!-- WHAT IT IS -->
<section class="mx-auto max-w-content px-4 py-16 sm:px-6">
	<h2 class="font-display text-2xl font-bold sm:text-3xl">What trusty-tools is</h2>
	<div class="mt-6 grid gap-6 md:grid-cols-2">
		<p class="text-foundry-secondary">
			A single Cargo workspace holding the whole trusty-* family — shared libraries, daemons and MCP
			servers, a multi-agent platform, and an orchestrator. Everything is co-located under
			<code class="text-sm">crates/</code>, so a change spanning several of them is one commit
			against one lockfile.
		</p>
		<p class="text-foundry-secondary">
			Each crate versions, tags, and publishes independently, and everything is MIT licensed.
			trusty-search, trusty-memory,
			<a href={MPM_DEFINITION_HREF} class="text-foundry-primary underline underline-offset-2"
				>trusty-mpm (the Multi-Agent Project Manager)</a
			>
			and trusty-review serve the Model Context Protocol, so they plug into Claude Code and any
			other MCP client without a bespoke integration.
		</p>
	</div>
	<dl class="mt-10 flex flex-wrap gap-x-10 gap-y-4">
		{#each FACTS as fact (fact.label)}
			<div>
				<dt class="eyebrow">{fact.label}</dt>
				<dd class="mt-1 font-mono text-sm text-foundry-text">{fact.value}</dd>
			</div>
		{/each}
	</dl>
</section>

<!-- FLAGSHIP TOOLS -->
<section class="mx-auto max-w-content px-4 pb-16 sm:px-6">
	<h2 id="flagships" class="scroll-mt-24 font-display text-2xl font-bold sm:text-3xl">
		Six flagship tools
	</h2>
	<p class="mt-3 max-w-2xl text-foundry-secondary">
		Each one has its own page — what it does, how it works and, once released, how to install it.
	</p>
	<!-- #8507: switch the link to https://tga.trustytools.dev once bobmatnyc/trusty-git-analytics#127 is live -->
	<p class="mt-3 max-w-2xl text-sm text-foundry-secondary">
		trusty-git-analytics (tga) and trusty-audit have moved to their own site, tga.trustytools.dev.
		Until it is live, see
		<a
			href="https://github.com/bobmatnyc/trusty-git-analytics"
			rel="noreferrer noopener"
			class="text-foundry-primary underline underline-offset-2">the repository</a
		>.
	</p>
	<div class="mt-8 grid gap-6 sm:grid-cols-2 lg:grid-cols-3">
		{#each FLAGSHIPS as flagship (flagship.name)}
			<!-- `min-w-0`: same grid-item rule as the install cards below — a grid
			     item's automatic minimum size is its content's min-content width.
			     The what's-new strip carries changelog prose whose min-content ran
			     to 367px, widening the card to 417px inside a 343px column and
			     scrolling the page sideways at 375px. #5200 surfaced this once the
			     suite actually ran; related to #5255, which named the 320px case. -->
			<article class="card flex min-w-0 flex-col">
				{#if !flagship.released}
					<p class="eyebrow mb-2">Not yet released</p>
				{/if}
				<h3 class="break-words font-display text-xl font-semibold">
					<a
						href="/tools/{flagship.slug}"
						class="text-foundry-primary underline decoration-1 underline-offset-4 hover:decoration-2"
					>
						{flagship.name}
					</a>
				</h3>
				<p class="mt-1 text-sm font-semibold text-foundry-text">{flagship.tagline}</p>
				<ul class="mt-4 space-y-2 text-sm text-foundry-secondary">
					{#each flagship.points as point (point)}
						<li class="flex gap-2">
							<span aria-hidden="true" class="mt-[0.45em] h-1 w-1 shrink-0 bg-foundry-primary"
							></span>
							<span>{point}</span>
						</li>
					{/each}
				</ul>
				<!-- `mt-auto`: the pitch bullets vary in length, so the link and the
				     strip below it are pinned to the card's foot and stay aligned
				     across the grid row. -->
				<p class="mt-auto pt-6">
					<a
						href="/tools/{flagship.slug}"
						class="font-mono text-xs uppercase tracking-wider text-foundry-primary"
					>
						{flagship.name} →
					</a>
				</p>

				{#if strips.get(flagship.name)}
					{@const strip = strips.get(flagship.name)!}
					<!-- What's new: build-time derived from the crate's own CHANGELOG.md,
					     newest release only. -->
					<div class="mt-4 border-t border-foundry-border pt-4">
						<p
							class="flex items-center gap-2 font-mono text-[11px] uppercase tracking-[0.18em] text-foundry-secondary"
						>
							<span>What’s new</span>
							<span aria-hidden="true" class="h-px flex-1 bg-foundry-border"></span>
						</p>
						<p class="mt-2 font-mono text-xs text-foundry-text">
							{strip.version}{#if strip.date && strip.date !== strip.version}<span
									class="text-foundry-secondary"
								>
									· {strip.date}</span
								>{/if}
						</p>
						<ul class="mt-2 space-y-1.5">
							{#each strip.items as item, index (index)}
								<li class="flex gap-2 text-xs leading-snug text-foundry-secondary">
									<span
										class="mt-px shrink-0 font-mono text-[10px] uppercase tracking-wider text-foundry-primary"
									>
										{item.category}
									</span>
									<!-- Two-line clamp, not a substring: cutting the string would
									     land mid-word and mid-markup. -->
									<span class="line-clamp-2 min-w-0">{item.text}</span>
								</li>
							{/each}
						</ul>
						<p class="mt-3">
							<a
								href="/whats-new#{flagship.name}"
								class="font-mono text-xs uppercase tracking-wider text-foundry-primary"
							>
								All changes →
							</a>
						</p>
					</div>
				{/if}
			</article>
		{/each}
	</div>
</section>

<!-- CRATE LINEUP -->
<section class="border-y border-foundry-border bg-foundry-raised">
	<div class="mx-auto max-w-content px-4 py-16 sm:px-6">
		<h2 class="font-display text-2xl font-bold sm:text-3xl">The rest of the lineup</h2>
		<p class="mt-3 max-w-2xl text-foundry-secondary">
			What else you can install today, and what is still being built. Shared libraries and internal
			tooling are left out — the workspace glob in the root
			<code class="text-sm">Cargo.toml</code> is the authoritative list of everything under
			<code class="text-sm">crates/</code>.
		</p>
		<div class="mt-8 grid gap-8 sm:grid-cols-2">
			{#each CRATE_GROUPS as group (group.group)}
				<div>
					<h3 class="eyebrow">{group.group}</h3>
					<ul class="mt-3 space-y-3">
						{#each group.crates as crate (crate.name)}
							<li>
								<p class="break-words font-mono text-sm text-foundry-text">{crate.name}</p>
								<p class="mt-0.5 text-sm text-foundry-secondary">{crate.description}</p>
							</li>
						{/each}
					</ul>
				</div>
			{/each}
		</div>
	</div>
</section>

<!-- INSTALL -->
<section class="mx-auto max-w-content px-4 py-16 sm:px-6">
	<h2 id="install" class="scroll-mt-24 font-display text-2xl font-bold sm:text-3xl">Install</h2>
	<p class="mt-3 max-w-2xl text-foundry-secondary">
		A bare <code class="text-sm">tctl install</code> brings up the managed crates in dependency order.
		Name one to install just that crate and whatever it needs at runtime.
	</p>
	<div class="mt-8 grid gap-6 lg:grid-cols-3">
		{#each INSTALL_OPTIONS as option (option.id)}
			<!-- `min-w-0`: a grid item's automatic minimum size is its content's
			     min-content width, and a `<pre>` never wraps. Without this the
			     card widens to the longest command and the whole page scrolls
			     sideways instead of the `<pre>` scrolling inside it. -->
			<div class="card flex min-w-0 flex-col">
				<h3 class="font-display text-lg font-semibold">{option.title}</h3>
				<p class="mt-1 text-sm text-foundry-secondary">{option.note}</p>
				<pre
					class="mt-4 overflow-x-auto rounded-sm border border-foundry-border bg-foundry-raised p-3 text-xs leading-relaxed text-foundry-text">{option.command}</pre>
			</div>
		{/each}
	</div>
	<p class="mt-6 max-w-3xl text-sm text-foundry-secondary">
		<span class="eyebrow">Managed by tctl</span><br />
		<span class="font-mono">{STABLE_SET.join(' · ')}</span>
	</p>
	<p class="mt-6 max-w-3xl text-sm text-foundry-secondary">
		The bootstrap installer verifies every downloaded tarball against its published SHA-256
		checksum. The install script itself is unsigned — read it first if you need higher assurance.
	</p>
	<!-- #5110: these three cards are the generic paths. The walkthrough is the
	     per-product one, and is the only place that says which macOS permission
	     a given product asks for. -->
	<p class="mt-6 max-w-3xl text-sm text-foundry-secondary">
		Installing one specific product? The
		<a href="/install" class="text-foundry-primary underline underline-offset-2"
			>install walkthrough</a
		> has the exact sequence for each of the eight, what it needs first, and the macOS permission it asks
		for.
	</p>
</section>

<!-- NEXT -->
<section class="mx-auto max-w-content px-4 pb-8 sm:px-6">
	<div class="card flex flex-col gap-4 sm:flex-row sm:items-center sm:justify-between">
		<div>
			<h2 class="font-display text-xl font-semibold">Read the documentation</h2>
			<p class="mt-1 text-sm text-foundry-secondary">
				Guides, references, and architecture decisions for every crate.
			</p>
		</div>
		<a href="/docs" class="btn btn-primary shrink-0">Browse docs</a>
	</div>
</section>
