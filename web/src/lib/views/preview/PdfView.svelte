<script lang="ts">
	import type { PdfDocument } from '$lib/models/preview/pdf';
	import type { PreviewVM } from '$lib/viewmodels/preview/PreviewVM.svelte';

	let { vm, document }: { vm: PreviewVM; document: PdfDocument } = $props();

	/** Renders at the device's pixel density, so the page stays sharp when CSS scales it down. */
	const SCALE = 1.5 * (globalThis.devicePixelRatio || 1);

	let canvas = $state<HTMLCanvasElement | null>(null);
	let failed = $state(false);

	$effect(() => {
		const target = canvas;
		const page = vm.page;
		if (!target) return;
		failed = false;
		document.render(page, target, SCALE).catch(() => (failed = true));
	});
</script>

<section class="pdf" aria-label="PDF preview">
	<nav class="pages">
		<button type="button" disabled={!vm.canPreviousPage} onclick={() => vm.previousPage()}>Previous page</button>
		<span data-testid="pdf-page">Page {vm.page} of {vm.pageCount}</span>
		<button type="button" disabled={!vm.canNextPage} onclick={() => vm.nextPage()}>Next page</button>
	</nav>
	{#if failed}<p role="alert">This page could not be shown.</p>{/if}
	<canvas bind:this={canvas} data-testid="pdf-canvas"></canvas>
</section>

<style>
	.pdf canvas {
		display: block;
		max-width: 100%;
		height: auto;
		border: 1px solid #ddd;
	}
	.pages {
		display: flex;
		gap: 0.5rem;
		align-items: center;
		margin-bottom: 0.5rem;
	}
</style>
