<script lang="ts">
	import type { SafeMarkdownHtml } from '$lib/models/preview/markdown';

	/** Only `renderMarkdown` output fits `SafeMarkdownHtml`: raw HTML in the source is escaped. */
	let { html }: { html: SafeMarkdownHtml } = $props();
</script>

<article class="markdown" data-testid="preview-markdown">
	<!-- eslint-disable-next-line svelte/no-at-html-tags -- renderMarkdown has raw HTML off, see deploy/web/README.md -->
	{@html html}
</article>

<style>
	.markdown {
		max-width: 50rem;
		overflow-wrap: anywhere;
	}
	.markdown :global(pre) {
		overflow-x: auto;
		background: #f6f8fa;
		padding: 0.5rem;
	}
</style>
