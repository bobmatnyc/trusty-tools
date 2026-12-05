<script lang="ts">
	/**
	 * Why: an article's lead media comes from the Blob store through
	 * `media-urls.json`, which fills after uploads; until then the page must
	 * still read well.
	 * What: the hero image when its URL is mapped (a hero with no URL renders
	 * nothing), then the video when its URL is mapped, else a "Video coming"
	 * box when the article names a video.
	 * Test: `src/lib/articles/articles.test.ts` covers the URL resolution;
	 * `tests/build-smoke.test.ts` checks the placeholder on the built page.
	 */
	import type { Article } from '$lib/articles/articles';

	let { article }: { article: Article } = $props();
</script>

{#if article.heroUrl}
	<img
		class="w-full rounded-lg border-[1.5px] border-foundry-border"
		src={article.heroUrl}
		alt={article.heroAlt}
		fetchpriority="high"
	/>
{/if}

{#if article.videoUrl}
	<!-- No captions file exists yet; the article body carries the same content. -->
	<!-- svelte-ignore a11y_media_has_caption -->
	<video
		class="w-full rounded-lg border-[1.5px] border-foundry-border bg-foundry-raised"
		controls
		preload="metadata"
		poster={article.posterUrl}
		src={article.videoUrl}
	></video>
{:else if article.video}
	<figure class="article-placeholder">
		<span class="article-placeholder-label">Video coming</span>
		<figcaption class="article-placeholder-caption">
			The video for this article is not published yet.
		</figcaption>
	</figure>
{/if}
