<script lang="ts">
	import type { UsageSnapshot } from '$lib/models/usage/types';
	import { formatSize } from '../drive/driveFormat';

	/** The daily used bytes as bars, scaled to `max`, with each day's limit as a tick. */
	let { snapshots, max }: { snapshots: UsageSnapshot[]; max: number } = $props();

	const WIDTH = 600;
	const HEIGHT = 120;
	const slot = $derived(WIDTH / Math.max(snapshots.length, 1));
	const y = (bytes: number) => HEIGHT - (bytes / max) * HEIGHT;
</script>

{#if snapshots.length === 0}
	<p class="empty">No daily figures yet: the first one is taken after midnight (UTC).</p>
{:else}
	<svg viewBox={`0 0 ${WIDTH} ${HEIGHT}`} role="img" aria-label={`Daily usage of the last ${snapshots.length} days`} preserveAspectRatio="none">
		{#each snapshots as snapshot, index (snapshot.day)}
			<rect class="used" x={index * slot + slot * 0.15} width={slot * 0.7} y={y(snapshot.usedBytes)} height={HEIGHT - y(snapshot.usedBytes)}>
				<title>{snapshot.day}: {formatSize(snapshot.usedBytes)} (peak {formatSize(snapshot.peakBytes)})</title>
			</rect>
			{#if snapshot.limitBytes !== null && snapshot.limitBytes !== undefined}
				<line class="limit" x1={index * slot} x2={(index + 1) * slot} y1={y(snapshot.limitBytes)} y2={y(snapshot.limitBytes)} />
			{/if}
		{/each}
	</svg>
	<p class="range">{snapshots[0]!.day} to {snapshots.at(-1)!.day}</p>
{/if}

<style>
	svg {
		display: block;
		width: 100%;
		height: 8rem;
	}
	.used {
		fill: var(--color-accent);
	}
	.limit {
		stroke: var(--color-danger);
		stroke-width: 2;
		vector-effect: non-scaling-stroke;
	}
	.range,
	.empty {
		margin: var(--space-2) 0 0;
		font-size: var(--text-sm);
		color: var(--color-text-muted);
	}
</style>
