<script lang="ts">
	/**
	 * Why: a reader follows the tutorials in a set order, so they are one
	 * ordered list on their own page.
	 * What: title and summary of each tutorial, in `order`, with the same row
	 * as the home page lists. Each row links to its `/articles/<slug>` page.
	 * Test: `tutorials-page.test.ts`.
	 */
	import ArticleListItem from '$lib/components/ArticleListItem.svelte';

	let { data } = $props();

	const description = 'Step-by-step tutorials for trusty-tools, in the order to read them.';
</script>

<svelte:head>
	<title>Tutorials — trusty-tools</title>
	<meta name="description" content={description} />
</svelte:head>

<section class="mx-auto max-w-3xl px-4 py-14 sm:px-6 sm:py-20">
	<h1 class="font-display text-3xl font-bold leading-tight tracking-tight sm:text-5xl">
		Tutorials
	</h1>
	<p class="mt-4 text-lg text-foundry-secondary">{description}</p>

	{#if data.tutorials.length > 0}
		<ol class="mt-10 space-y-4">
			{#each data.tutorials as article (article.slug)}
				<ArticleListItem {article} />
			{/each}
		</ol>
	{:else}
		<p class="mt-10 text-foundry-secondary">No tutorials are published yet.</p>
	{/if}
</section>
