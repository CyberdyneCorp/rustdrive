<script lang="ts">
	import type { Label } from '$lib/models/labels/types';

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
		<li class="chip">
			<!-- style: sets the color through the CSSOM, which the CSP allows (no inline style attribute). -->
			<span class="swatch" style:background-color={label.color}></span>
			<span>{label.name}</span>
			{#if onRemove}
				<button type="button" class="remove" aria-label={`Remove label ${label.name}`} {disabled} onclick={() => onRemove(label)}
					>×</button
				>
			{/if}
		</li>
	{/each}
</ul>

<style>
	.chips {
		display: inline-flex;
		flex-wrap: wrap;
		gap: 0.25rem;
		list-style: none;
		padding: 0;
		margin: 0 0 0 0.5rem;
		vertical-align: middle;
	}
	.chip {
		display: inline-flex;
		align-items: center;
		gap: 0.25rem;
		border: 1px solid #ccc;
		border-radius: 999px;
		padding: 0 0.5rem;
		font-size: 0.8rem;
	}
	.swatch {
		width: 0.6rem;
		height: 0.6rem;
		border-radius: 50%;
	}
	.remove {
		border: none;
		background: none;
		cursor: pointer;
		padding: 0;
	}
</style>
