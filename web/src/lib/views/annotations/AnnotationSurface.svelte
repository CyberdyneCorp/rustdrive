<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { AnnotationTool } from '$lib/viewmodels/annotations/anchors';
	import type { AnnotationLayerVM } from '$lib/viewmodels/annotations/AnnotationLayerVM.svelte';
	import BoxSurface from './BoxSurface.svelte';
	import TextSurface from './TextSurface.svelte';
	import TimelineSurface from './TimelineSurface.svelte';

	interface Props {
		/** Without a layer, the preview is shown as it is. */
		layer?: AnnotationLayerVM;
		tool: AnnotationTool;
		/** For boxes: the page shown (images are page 1). */
		page?: number;
		children: Snippet;
	}

	/** Wraps a preview in the annotation tool for its kind. */
	let { layer, tool, page = 1, children }: Props = $props();
</script>

{#if !layer}
	{@render children()}
{:else if tool === 'box'}
	<BoxSurface {layer} {page}>{@render children()}</BoxSurface>
{:else if tool === 'text'}
	<TextSurface {layer}>{@render children()}</TextSurface>
{:else}
	<TimelineSurface {layer}>{@render children()}</TimelineSurface>
{/if}
