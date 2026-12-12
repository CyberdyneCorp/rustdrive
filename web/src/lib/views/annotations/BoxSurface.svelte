<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { Anchor } from '$lib/models/annotations/types';
	import type { AnnotationLayerVM } from '$lib/viewmodels/annotations/AnnotationLayerVM.svelte';

	/**
	 * An image or PDF page that can be annotated by dragging a box over it. The boxes are drawn
	 * in percent of the page, so they stay in place at any size.
	 */
	let { layer, page, children }: { layer: AnnotationLayerVM; page: number; children: Snippet } = $props();

	let surface = $state<HTMLElement | null>(null);

	const percent = (value: number) => `${value * 100}%`;

	function at(event: PointerEvent): { x: number; y: number } {
		const rect = surface!.getBoundingClientRect();
		return { x: event.clientX - rect.left, y: event.clientY - rect.top };
	}

	function start(event: PointerEvent): void {
		if (event.button !== 0 || !surface) return;
		event.preventDefault();
		surface.setPointerCapture?.(event.pointerId);
		const rect = surface.getBoundingClientRect();
		layer.startBox(at(event), { width: rect.width, height: rect.height }, page);
	}

	function move(event: PointerEvent): void {
		if (layer.drag) layer.moveBox(at(event));
	}

	/** The box of `anchor` when it is one on this page. */
	const boxOf = (anchor: Anchor) => (anchor.type === 'bbox' && anchor.page === page ? anchor : null);
	/** The box being dragged, or else the one drawn and not saved yet. */
	const pending = $derived(layer.dragBox ?? layer.draft);
</script>

{#snippet frame(anchor: Anchor | null, className: string)}
	{@const box = anchor && boxOf(anchor)}
	{#if box}
		<span
			class={className}
			style:left={percent(box.x)}
			style:top={percent(box.y)}
			style:width={percent(box.w)}
			style:height={percent(box.h)}
		></span>
	{/if}
{/snippet}

<div class="box-surface" data-testid="annotation-box-surface">
	{@render children()}
	<div
		class="draw"
		bind:this={surface}
		role="application"
		aria-label="Drag to draw a box and annotate it"
		onpointerdown={start}
		onpointermove={move}
		onpointerup={() => layer.endBox()}
		onpointercancel={() => layer.endBox()}
	>
		{@render frame(pending, 'drafting')}
	</div>
	{#each layer.boxesOn(page) as item (item.annotation.id)}
		{@const box = boxOf(item.annotation.anchor)!}
		<button
			type="button"
			class="box"
			class:older={item.older}
			class:selected={item.annotation.id === layer.selectedId}
			style:left={percent(box.x)}
			style:top={percent(box.y)}
			style:width={percent(box.w)}
			style:height={percent(box.h)}
			aria-label="{item.text || item.label}{item.older ? ' (older version)' : ''}"
			title={item.older ? 'Made on an older version' : item.text}
			onclick={() => layer.select(item.annotation.id)}
		></button>
	{/each}
</div>

<style>
	.box-surface {
		position: relative;
		display: inline-block;
		max-width: 100%;
		line-height: 0;
	}
	.draw {
		position: absolute;
		inset: 0;
		cursor: crosshair;
		touch-action: none;
	}
	.box {
		position: absolute;
		padding: 0;
		background: color-mix(in srgb, var(--color-highlight-strong) 25%, transparent);
		border: 2px solid var(--color-highlight-strong);
		cursor: pointer;
	}
	.box.older {
		border-style: dashed;
		border-color: var(--color-text-muted);
		background: var(--color-highlight-muted);
	}
	.box.selected {
		border-color: var(--color-warning);
		background: color-mix(in srgb, var(--color-warning) 30%, transparent);
	}
	.drafting {
		position: absolute;
		border: 2px dashed var(--color-accent);
		background: color-mix(in srgb, var(--color-accent) 12%, transparent);
		pointer-events: none;
	}
</style>
