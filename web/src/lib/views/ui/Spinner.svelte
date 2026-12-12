<script lang="ts">
	/** A loading indicator with an accessible name (a status, so it is announced politely). */
	interface Props {
		label?: string;
		/** Shows the label next to the spinner too. */
		showLabel?: boolean;
	}

	let { label = 'Loading', showLabel = false }: Props = $props();
</script>

<span class="spinner" role="status" aria-label={label}>
	<span class="ring" aria-hidden="true"></span>
	{#if showLabel}<span class="text" aria-hidden="true">{label}</span>{/if}
</span>

<style>
	.spinner {
		display: inline-flex;
		align-items: center;
		gap: var(--space-2);
		color: var(--color-text-muted);
	}
	.ring {
		width: 1.125rem;
		height: 1.125rem;
		border-radius: 50%;
		border: 2px solid var(--color-border-strong);
		border-top-color: var(--color-accent);
		animation: spin 0.8s linear infinite;
	}
	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}
</style>
