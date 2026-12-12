<script lang="ts">
	import type { AnnotationLayerVM } from '$lib/viewmodels/annotations/AnnotationLayerVM.svelte';
	import type { PreviewVM } from '$lib/viewmodels/preview/PreviewVM.svelte';
	import AnnotationSurface from '../annotations/AnnotationSurface.svelte';

	let { vm, layer }: { vm: PreviewVM; layer?: AnnotationLayerVM } = $props();

	let canvas = $state<HTMLCanvasElement | null>(null);

	// Redraws when the canvas, the page or the document changes (renderPage reads them).
	$effect(() => {
		if (canvas) void vm.renderPage(canvas);
	});
</script>

<section class="pdf" aria-label="PDF preview">
	<nav class="pages">
		<button type="button" disabled={!vm.canPreviousPage} onclick={() => vm.previousPage()}>Previous page</button>
		<span data-testid="pdf-page">Page {vm.page} of {vm.pageCount}</span>
		<button type="button" disabled={!vm.canNextPage} onclick={() => vm.nextPage()}>Next page</button>
	</nav>
	{#if vm.pageFailed}<p role="alert">This page could not be shown.</p>{/if}
	<AnnotationSurface {layer} tool="box" page={vm.page}>
		<div role="img" aria-label="Page {vm.page} of {vm.pageCount} of {vm.file?.name ?? 'the PDF'}">
			<canvas bind:this={canvas} aria-hidden="true" data-testid="pdf-canvas"></canvas>
		</div>
	</AnnotationSurface>
</section>

<style>
	.pdf canvas {
		display: block;
		max-width: 100%;
		height: auto;
		border: 1px solid var(--color-border);
	}
	.pages {
		display: flex;
		gap: 0.5rem;
		align-items: center;
		margin-bottom: 0.5rem;
	}
</style>
