<!--
  Why: every page carries the friendly robot as a faint full-screen backdrop.
  What: one decorative <picture>, fixed behind all content. Portrait viewports
  get a head-centred crop, landscape viewports the whole art. It never takes
  pointer events and assistive technology does not see it. The negative
  z-index paints it above the canvas colour (which `body` propagates) and below
  everything else, so `html` must not gain a background of its own.
  In the light theme a mask fades the art under the text column (`column`, the
  page's max width) so text keeps 4.5:1; the margins beside it stay fuller.
  Test: `SiteBackdrop.test.ts`; `tests/build-smoke.test.ts`, "puts the
  decorative backdrop on every page".
-->
<script lang="ts">
	let { column = '68rem' }: { column?: string } = $props();
</script>

<div class="site-backdrop" aria-hidden="true" style:--column={column}>
	<picture>
		<source
			media="(orientation: portrait)"
			type="image/avif"
			srcset="/backdrop/robot-portrait-480.avif 480w, /backdrop/robot-portrait-720.avif 720w"
			sizes="50vh"
		/>
		<source
			media="(orientation: portrait)"
			type="image/webp"
			srcset="/backdrop/robot-portrait-480.webp 480w, /backdrop/robot-portrait-720.webp 720w"
			sizes="50vh"
		/>
		<source media="(orientation: portrait)" srcset="/backdrop/robot-portrait-720.jpg" />
		<source
			type="image/avif"
			srcset="/backdrop/robot-landscape-960.avif 960w, /backdrop/robot-landscape-1448.avif 1448w"
			sizes="100vw"
		/>
		<source
			type="image/webp"
			srcset="/backdrop/robot-landscape-960.webp 960w, /backdrop/robot-landscape-1448.webp 1448w"
			sizes="100vw"
		/>
		<img
			src="/backdrop/robot-landscape-1448.jpg"
			alt=""
			decoding="async"
			fetchpriority="low"
			draggable="false"
		/>
	</picture>
</div>

<style>
	/* `lvh` holds the size still while a mobile browser's toolbar slides. */
	.site-backdrop {
		position: fixed;
		top: 0;
		left: 0;
		z-index: -10;
		width: 100%;
		height: 100vh;
		height: 100lvh;
		overflow: hidden;
		pointer-events: none;
		user-select: none;
		/* `SiteBackdrop.test.ts` recomputes text contrast from `opacity` and
		   `--under-text`; raise any of them only with that test green. */
		opacity: 0.08;
		/* Light theme: share of that opacity left under the text column. On a
		   screen narrower than the column this covers the whole width. */
		--under-text: 0.42;
		--shade: rgb(0 0 0 / var(--under-text));
		--edge: calc(50% - var(--column) / 2);
		--far-edge: calc(50% + var(--column) / 2);
		-webkit-mask-image: linear-gradient(
			to right,
			#000 calc(var(--edge) - 8rem),
			var(--shade) var(--edge),
			var(--shade) var(--far-edge),
			#000 calc(var(--far-edge) + 8rem)
		);
		mask-image: linear-gradient(
			to right,
			#000 calc(var(--edge) - 8rem),
			var(--shade) var(--edge),
			var(--shade) var(--far-edge),
			#000 calc(var(--far-edge) + 8rem)
		);
	}

	/* Dark theme: dim enough that even a white pixel keeps 4.5:1, so no mask. */
	:global(.dark) .site-backdrop {
		opacity: 0.07;
		-webkit-mask-image: none;
		mask-image: none;
	}

	img {
		width: 100%;
		height: 100%;
		object-fit: cover;
		object-position: 30% 10%;
	}

	/* Keeps the orange readable at low light-theme strength. No colour can be
	   darker than the black the contrast test assumes. */
	:global(html:not(.dark)) img {
		filter: saturate(1.6);
	}

	@media (orientation: portrait) {
		img {
			object-position: 50% 60%;
		}
	}

	@media print {
		.site-backdrop {
			display: none;
		}
	}
</style>
