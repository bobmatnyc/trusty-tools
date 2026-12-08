<script lang="ts">
	/**
	 * Why: the home lists and the article page show the same meta line, so it
	 * is written once.
	 * What: kind, "Coming in <release>", the date when set, and a Draft stamp
	 * (drafts render only in previews, so the stamp never reaches production).
	 */
	import { formatDate, type Article } from '$lib/articles/articles';

	let { article }: { article: Article } = $props();

	const KIND_LABEL: Record<Article['kind'], string> = {
		feature: 'Feature',
		'how-to': 'How-to',
		guide: 'Guide',
		tutorial: 'Tutorial'
	};
</script>

<p class="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-xs uppercase tracking-wider">
	<span class="text-foundry-secondary">{KIND_LABEL[article.kind]}</span>
	{#if article.coming}
		<span class="badge">Coming in {article.coming}</span>
	{/if}
	{#if article.date}
		<time datetime={article.date} class="text-foundry-secondary">{formatDate(article.date)}</time>
	{/if}
	{#if article.status === 'draft'}
		<span class="badge article-draft-badge">Draft</span>
	{/if}
</p>
