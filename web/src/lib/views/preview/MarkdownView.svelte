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
		padding: var(--space-5) var(--space-7);
		overflow-wrap: anywhere;
		line-height: 1.65;
		font-size: var(--text-lg);
		background: var(--color-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
		box-shadow: var(--shadow-sm);
	}
	.markdown :global(pre) {
		overflow-x: auto;
	}
	.markdown :global(blockquote) {
		margin: 0;
		padding-left: var(--space-4);
		border-left: 3px solid var(--color-border-strong);
		color: var(--color-text-muted);
	}
</style>
