<script lang="ts">
	import { formatAr } from '$lib/models/credits/types';
	import type { ArweaveArchive } from '$lib/models/storage/types';
	import { formatDate } from '../drive/driveFormat';

	/** A file's Arweave archives, newest first, with the item and bundle transaction IDs. */
	let { archives }: { archives: ArweaveArchive[] } = $props();
</script>

{#if archives.length === 0}
	<p class="empty">Not archived.</p>
{:else}
	<ul class="archives">
		{#each archives as archive (archive.id)}
			<li data-testid="archive">
				<span class="state">{archive.state}</span>
				<span>{archive.mode === 'full' ? 'full' : 'anchor only'}</span>
				{#if archive.shredded}<span class="shredded">key destroyed</span>{/if}
				{#if archive.itemId}<span>item <code>{archive.itemId}</code></span>{/if}
				{#if archive.bundleTx}<span>transaction <code>{archive.bundleTx}</code></span>{/if}
				{#if archive.state === 'submitted'}<span>{archive.confirmations} confirmations</span>{/if}
				{#if archive.failedReason}<span class="reason">{archive.failedReason}</span>{/if}
				<span>{formatAr(archive.cost)} AR</span>
				<time datetime={archive.updatedAt}>{formatDate(archive.updatedAt)}</time>
			</li>
		{/each}
	</ul>
{/if}

<style>
	.archives {
		list-style: none;
		padding: 0;
		margin: 0;
		display: grid;
		gap: 0.5rem;
	}
	li {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem 0.5rem;
		align-items: baseline;
	}
	code {
		overflow-wrap: anywhere;
	}
	.state {
		font-weight: 600;
	}
	.shredded,
	.reason {
		color: var(--color-danger);
	}
	.empty {
		color: var(--color-text-muted);
	}
</style>
