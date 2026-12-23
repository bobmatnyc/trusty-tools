<script lang="ts">
	/**
	 * Why: the home page lists and `/tutorials` show an article the same way,
	 * so the row is written once.
	 * What: one `<li>`: linked title, one-line summary, meta line.
	 * Test: `src/routes/tutorials/tutorials-page.test.ts`.
	 */
	import type { Article } from '$lib/articles/articles';
	import ArticleMeta from './ArticleMeta.svelte';

	let { article }: { article: Article } = $props();
</script>

<li class="border-t border-foundry-border pt-4">
	<h3 class="font-display text-lg font-semibold">
		<a
			href="/articles/{article.slug}"
			class="text-foundry-primary underline decoration-1 underline-offset-4 hover:decoration-2"
			>{article.title}</a
		>
	</h3>
	<p class="mt-1 text-sm text-foundry-secondary">{article.summary}</p>
	<div class="mt-2"><ArticleMeta {article} /></div>
</li>
