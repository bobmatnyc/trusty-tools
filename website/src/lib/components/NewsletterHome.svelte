<script lang="ts">
	/**
	 * Why: the home page leads with the newsletter (owner plan, df-T8y): the
	 * newest feature, what is coming, then how-tos and guides.
	 * What: renders `homeSections()` output. Every section with no article is
	 * omitted, and with no article at all (production before any is `ready`)
	 * nothing renders, so the page falls through to the existing content.
	 * Test: `src/lib/articles/articles.test.ts` (`homeSections`);
	 * `tests/build-smoke.test.ts` checks the built home page.
	 */
	import type { Article, HomeSections } from '$lib/articles/articles';
	import ArticleMeta from './ArticleMeta.svelte';

	let { sections }: { sections: HomeSections } = $props();

	const lists = $derived(
		[
			{ id: 'coming', title: 'Coming', items: sections.coming },
			{ id: 'features', title: 'Features', items: sections.features },
			{ id: 'how-tos', title: 'How-tos', items: sections.howTos },
			{ id: 'guides', title: 'Guides', items: sections.guides }
		].filter((list) => list.items.length > 0)
	);

	const linkClass =
		'text-foundry-primary underline decoration-1 underline-offset-4 hover:decoration-2';
</script>

{#snippet item(article: Article)}
	<li class="border-t border-foundry-border pt-4">
		<h3 class="font-display text-lg font-semibold">
			<a href="/articles/{article.slug}" class={linkClass}>{article.title}</a>
		</h3>
		<p class="mt-1 text-sm text-foundry-secondary">{article.summary}</p>
		<div class="mt-2"><ArticleMeta {article} /></div>
	</li>
{/snippet}

{#if sections.lead || lists.length > 0}
	<section id="articles" aria-label="Articles" class="scroll-mt-24 border-b border-foundry-border">
		<div class="mx-auto max-w-content px-4 py-12 sm:px-6 sm:py-16">
			{#if sections.lead}
				{@const lead = sections.lead}
				<div class="card grid gap-8 md:grid-cols-2 md:items-center">
					<div class="min-w-0">
						<p class="eyebrow">Latest feature</p>
						<h2 class="mt-3 break-words font-display text-3xl font-bold leading-tight sm:text-4xl">
							<a href="/articles/{lead.slug}" class={linkClass}>{lead.title}</a>
						</h2>
						<p class="mt-4 text-foundry-secondary">{lead.summary}</p>
						<div class="mt-4"><ArticleMeta article={lead} /></div>
						<p class="mt-6">
							<a href="/articles/{lead.slug}" class="btn btn-primary">Read the article</a>
						</p>
					</div>
					{#if lead.heroUrl}
						<img
							class="w-full min-w-0 rounded border-[1.5px] border-foundry-border"
							src={lead.heroUrl}
							alt={lead.heroAlt}
						/>
					{/if}
				</div>
			{/if}

			<div class="mt-12 flex flex-wrap gap-10">
				{#each lists as list (list.id)}
					<div class="min-w-0 grow basis-72">
						<h2 id={list.id} class="scroll-mt-24 font-display text-2xl font-bold">{list.title}</h2>
						<ul class="mt-4 space-y-4">
							{#each list.items as article (article.slug)}
								{@render item(article)}
							{/each}
						</ul>
					</div>
				{/each}
			</div>
		</div>
	</section>
{/if}
