<script lang="ts">
	import type { UsageVM } from '$lib/viewmodels/usage/UsageVM.svelte';
	import { figureLabel, figureText } from './usageText';

	/** The shell's storage figures: the caller's cap when set, then the organization's limit. */
	let { usage }: { usage: UsageVM } = $props();
</script>

{#if usage.figures.length > 0}
	<section class="usage" aria-label="Storage usage">
		{#each usage.figures as figure (figure.scope)}
			<div class="figure" data-testid="usage-figure" data-band={figure.band}>
				<p class="line">
					<span class="label">{figureLabel(figure.scope)}</span>
					<span class="value">{figureText(figure)}</span>
				</p>
				{#if figure.percent !== null}
					<meter
						min="0"
						max="100"
						low="80"
						high="95"
						optimum="0"
						value={Math.min(figure.percent, 100)}
						aria-label={`${figureLabel(figure.scope)}: ${figure.percent} % used`}
						class={`band-${figure.band}`}
					></meter>
				{/if}
			</div>
		{/each}
	</section>
{/if}

<style>
	.usage {
		display: flex;
		flex-direction: column;
		gap: var(--space-2);
		padding: var(--space-2) var(--space-3);
	}
	.line {
		display: flex;
		flex-wrap: wrap;
		justify-content: space-between;
		gap: 0 var(--space-2);
		margin: 0 0 var(--space-1);
		font-size: var(--text-xs);
		color: var(--color-text-muted);
	}
	.label {
		font-weight: 600;
	}
	.value {
		white-space: nowrap;
	}
	meter {
		display: block;
		width: 100%;
		height: 0.375rem;
		border: 0;
		border-radius: var(--radius-sm, 999px);
		background: var(--color-border);
	}
	meter::-webkit-meter-bar {
		border: 0;
		border-radius: 999px;
		background: var(--color-border);
	}
	meter::-webkit-meter-optimum-value,
	meter::-webkit-meter-suboptimum-value,
	meter::-webkit-meter-even-less-good-value {
		border-radius: 999px;
		background: var(--usage-color);
	}
	meter::-moz-meter-bar {
		border-radius: 999px;
		background: var(--usage-color);
	}
	.band-0 {
		--usage-color: var(--color-accent);
	}
	.band-80 {
		--usage-color: var(--color-warning);
	}
	.band-95 {
		--usage-color: var(--color-danger);
	}
	.band-100 {
		--usage-color: var(--color-danger);
	}
	[data-band='100'] .value {
		font-weight: 700;
		color: var(--color-danger);
	}
</style>
