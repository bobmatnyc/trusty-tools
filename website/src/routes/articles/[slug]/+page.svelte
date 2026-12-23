<script lang="ts">
	/**
	 * Why: the article page is a shell around build-time HTML, so changing what
	 * an article says never means editing Svelte.
	 * What: title (the only h1), summary, meta line, lead media, body, back
	 * link. `{@html}` is safe for the same reason the flagship pages' is: the
	 * HTML was rendered at build time by `$lib/articles/render` from files in
	 * this repository, with raw HTML refused.
	 */
	import ArticleMedia from '$lib/components/ArticleMedia.svelte';
	import ArticleMeta from '$lib/components/ArticleMeta.svelte';

	let { data } = $props();
	const article = $derived(data.article);
	// A tutorial is listed on `/tutorials`, not on the home page.
	const back = $derived(
		article.kind === 'tutorial'
			? { href: '/tutorials', label: 'All tutorials' }
			: { href: '/#articles', label: 'All articles' }
	);
</script>

<svelte:head>
	<title>{article.title} — trusty-tools</title>
	<meta name="description" content={article.summary} />
	{#if article.status === 'draft'}
		<meta name="robots" content="noindex" />
	{/if}
</svelte:head>

<article class="mx-auto max-w-3xl px-4 py-14 sm:px-6 sm:py-20">
	<p>
		<a href={back.href} class="font-mono text-xs uppercase tracking-wider text-foundry-primary">
			← {back.label}
		</a>
	</p>
	<h1
		class="mt-6 break-words font-display text-3xl font-bold leading-tight tracking-tight sm:text-5xl"
	>
		{article.title}
	</h1>
	<p class="mt-4 text-lg text-foundry-secondary">{article.summary}</p>
	<div class="mt-6">
		<ArticleMeta {article} />
		{#if article.author}
			<p class="mt-2 text-sm text-foundry-secondary">By {article.author}</p>
		{/if}
	</div>

	<div class="mt-10 flex flex-col gap-6">
		<ArticleMedia {article} />
	</div>

	<!-- eslint-disable-next-line svelte/no-at-html-tags -- build-time HTML, see above -->
	<div class="doc-prose article-prose mt-10">{@html article.html}</div>

	<p class="mt-16 border-t border-foundry-border pt-6">
		<a href={back.href} class="font-mono text-xs uppercase tracking-wider text-foundry-primary">
			← {back.label}
		</a>
	</p>
</article>
