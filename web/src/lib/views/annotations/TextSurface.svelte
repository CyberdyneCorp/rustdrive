<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { AnnotationLayerVM } from '$lib/viewmodels/annotations/AnnotationLayerVM.svelte';
	import { paintHighlights } from './highlights';
	import { selectionOffsets } from './textOffsets';

	/** Text or Markdown that can be annotated by selecting a range of it. */
	let { layer, children }: { layer: AnnotationLayerVM; children: Snippet } = $props();

	let container = $state<HTMLElement | null>(null);

	// A selection made inside the text, by pointer or keyboard, becomes the draft.
	$effect(() => {
		const element = container;
		if (!element) return;
		const document = element.ownerDocument;
		const onChange = () => {
			const selection = document.getSelection();
			const offsets = selection && selection.rangeCount > 0 ? selectionOffsets(element, selection.getRangeAt(0)) : null;
			if (offsets) layer.selectText(offsets.start, offsets.end);
		};
		document.addEventListener('selectionchange', onChange);
		return () => document.removeEventListener('selectionchange', onChange);
	});

	// Repainted whenever the ranges or the selected annotation change.
	$effect(() => {
		if (container) return paintHighlights(container, layer.textRanges, layer.selectedId);
	});
</script>

<div class="text-surface" bind:this={container} data-testid="annotation-text-surface">
	{@render children()}
</div>

<style>
	:global(::highlight(rustdrive-annotation)) {
		background-color: var(--color-highlight);
	}
	:global(::highlight(rustdrive-annotation-older)) {
		background-color: var(--color-highlight-muted);
		text-decoration: underline dashed var(--color-text-muted);
	}
	:global(::highlight(rustdrive-annotation-selected)) {
		background-color: var(--color-highlight-strong);
	}
</style>
