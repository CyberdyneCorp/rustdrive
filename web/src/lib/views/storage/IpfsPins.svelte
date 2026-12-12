<script lang="ts">
	import type { IpfsPin } from '$lib/models/storage/types';
	import { formatDate } from '../drive/driveFormat';

	/** A file's IPFS pins, newest first, each with its CID (and a copy action) once verified. */
	let { pins, copied, onCopy }: { pins: IpfsPin[]; copied: string | null; onCopy: (cid: string) => void } = $props();
</script>

{#if pins.length === 0}
	<p class="empty">Not pinned.</p>
{:else}
	<ul class="pins">
		{#each pins as pin, index (index)}
			<li data-testid="pin">
				<span class="state">{pin.state}</span>
				{#if pin.shredded}<span class="shredded">key destroyed</span>{/if}
				{#if pin.remoteState}<span>remote: {pin.remoteState}</span>{/if}
				{#if pin.cid}
					<code>{pin.cid}</code>
					<button type="button" aria-label={`Copy CID ${pin.cid}`} onclick={() => onCopy(pin.cid!)}>
						{copied === pin.cid ? 'Copied' : 'Copy'}
					</button>
				{/if}
				{#if pin.reason}<span class="reason">{pin.reason}</span>{/if}
				<time datetime={pin.updatedAt}>{formatDate(pin.updatedAt)}</time>
			</li>
		{/each}
	</ul>
{/if}
<p class="visually-hidden" role="status">{copied ? 'CID copied' : ''}</p>

<style>
	.visually-hidden {
		position: absolute;
		width: 1px;
		height: 1px;
		overflow: hidden;
		clip-path: inset(50%);
		white-space: nowrap;
	}
	.pins {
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
