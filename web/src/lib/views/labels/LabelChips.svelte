<script lang="ts">
	import type { Label } from '$lib/models/labels/types';
	import Icon from '../ui/Icon.svelte';

	interface Props {
		labels: Label[];
		/** Shows a remove button on each chip. */
		onRemove?: (label: Label) => void;
		disabled?: boolean;
	}

	let { labels, onRemove, disabled = false }: Props = $props();
</script>

<ul class="chips" aria-label="Labels">
	{#each labels as label (label.id)}
		<!-- style: sets the color through the CSSOM, which the CSP allows (no inline style attribute). -->
		<li class="chip" style:--label-color={label.color}>
			<span class="swatch" style:background-color={label.color}></span>
			<span>{label.name}</span>
			{#if onRemove}
				<button type="button" class="remove" aria-label={`Remove label ${label.name}`} title={`Remove label ${label.name}`} {disabled} onclick={() => onRemove(label)}
					><Icon name="close" size={12} /></button
				>
			{/if}
		</li>
	{/each}
</ul>

<style>
	.chips {
		display: inline-flex;
		flex-wrap: wrap;
		gap: var(--space-1);
		list-style: none;
		padding: 0;
		margin: 0;
		vertical-align: middle;
	}
	.chip {
		--label-color: var(--color-text-muted);
		display: inline-flex;
		align-items: center;
		gap: 0.375rem;
		padding: 0 0.5rem;
		border-radius: var(--radius-full);
		font-size: var(--text-xs);
		font-weight: 600;
		line-height: 1.375rem;
		white-space: nowrap;
		/* The name keeps the text color: a user-chosen label color may be too light or dark to read. */
		color: var(--color-text);
		background: color-mix(in srgb, var(--label-color) 14%, var(--color-surface));
		border: 1px solid color-mix(in srgb, var(--label-color) 26%, transparent);
	}
	.swatch {
		flex: none;
		box-shadow: 0 0 0 1px color-mix(in srgb, var(--color-text) 20%, transparent);
		width: 0.5rem;
		height: 0.5rem;
		border-radius: 50%;
	}
	.remove {
		min-height: 1rem;
		width: 1rem;
		margin-right: -0.25rem;
		padding: 0;
		color: inherit;
		background: none;
		border: none;
		border-radius: 50%;
		box-shadow: none;
	}
	.remove:hover:not(:disabled) {
		background: color-mix(in srgb, var(--label-color) 25%, transparent);
	}
</style>
