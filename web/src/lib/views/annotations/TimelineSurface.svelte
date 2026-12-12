<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { Anchor } from '$lib/models/annotations/types';
	import { timelineSpan } from '$lib/viewmodels/annotations/anchors';
	import type { AnnotationLayerVM } from '$lib/viewmodels/annotations/AnnotationLayerVM.svelte';

	/**
	 * Audio or video that can be annotated by marking a start and an end while it plays. The
	 * time ranges are drawn on a timeline below it; picking one jumps to its start.
	 */
	let { layer, children }: { layer: AnnotationLayerVM; children: Snippet } = $props();

	let wrapper = $state<HTMLElement | null>(null);
	let media = $state<HTMLMediaElement | null>(null);
	let durationMs = $state(0);

	$effect(() => {
		const element = wrapper?.querySelector<HTMLMediaElement>('audio, video') ?? null;
		media = element;
		if (!element) return;
		const update = () => (durationMs = Number.isFinite(element.duration) ? element.duration * 1000 : 0);
		update();
		element.addEventListener('loadedmetadata', update);
		element.addEventListener('durationchange', update);
		return () => {
			element.removeEventListener('loadedmetadata', update);
			element.removeEventListener('durationchange', update);
		};
	});

	const spanOf = (anchor: Anchor | null) => (anchor ? timelineSpan(anchor, durationMs) : null);
	const draftSpan = $derived(spanOf(layer.draft));

	function mark(): void {
		if (media) layer.markTime(media.currentTime * 1000);
	}

	function jump(id: string, anchor: Anchor): void {
		layer.select(id);
		if (media && anchor.type === 'time_range') media.currentTime = anchor.startMs / 1000;
	}
</script>

<div class="timeline-surface" bind:this={wrapper} data-testid="annotation-timeline-surface">
	{@render children()}
	<div class="controls">
		<button type="button" onclick={mark} disabled={!media}>{layer.markingEnd ? 'Mark end' : 'Mark start'}</button>
	</div>
	<div class="timeline" aria-label="Annotated time ranges">
		{#if draftSpan}
			<span class="range drafting" style:left="{draftSpan.left}%" style:width="{draftSpan.width}%"></span>
		{/if}
		{#each layer.timeRanges as item (item.annotation.id)}
			{@const span = spanOf(item.annotation.anchor)}
			{#if span}
				<button
					type="button"
					class="range"
					class:older={item.older}
					class:selected={item.annotation.id === layer.selectedId}
					style:left="{span.left}%"
					style:width="{span.width}%"
					aria-label="{item.label}{item.older ? ' (older version)' : ''}"
					title={item.text}
					onclick={() => jump(item.annotation.id, item.annotation.anchor)}
				></button>
			{/if}
		{/each}
	</div>
</div>

<style>
	.controls {
		margin: 0.25rem 0;
	}
	.timeline {
		position: relative;
		height: 0.75rem;
		background: var(--color-border);
		border-radius: 0.25rem;
	}
	.range {
		position: absolute;
		top: 0;
		bottom: 0;
		min-width: 0.25rem;
		padding: 0;
		border: none;
		background: var(--color-highlight-strong);
		cursor: pointer;
	}
	.range.older {
		background: repeating-linear-gradient(45deg, var(--color-border-strong), var(--color-border-strong) 4px, var(--color-border-strong) 4px, var(--color-border-strong) 8px);
	}
	.range.selected {
		background: var(--color-warning);
	}
	.range.drafting {
		background: var(--color-accent);
		pointer-events: none;
	}
</style>
