<script lang="ts">
	import type { UploadEntry, UploadQueueVM } from '$lib/viewmodels/upload/UploadQueueVM.svelte';
	import { formatSize } from '../drive/driveFormat';
	import { refusalText } from '../usage/usageText';

	interface Props {
		queue: UploadQueueVM;
	}

	let { queue }: Props = $props();

	const STATUS_TEXT: Record<UploadEntry['status'], string> = {
		queued: 'Waiting',
		uploading: 'Uploading',
		paused: 'Paused',
		done: 'Done',
		failed: 'Failed',
		cancelled: 'Cancelled',
		interrupted: 'Interrupted: choose the file again to resume'
	};

	function statusText(entry: UploadEntry): string {
		if (entry.rejection !== null) return 'Rejected by an upload hook';
		return entry.quota === null ? STATUS_TEXT[entry.status] : 'Failed: storage quota exceeded';
	}
</script>

{#if queue.entries.length > 0}
	<section class="uploads" aria-label="Uploads">
		<header>
			<h2>Uploads</h2>
			<button type="button" class="button-sm button-ghost" onclick={() => queue.clearFinished()}>Clear finished</button>
		</header>
		<ul>
			{#each queue.entries as entry (entry.id)}
				<li data-testid="upload-entry">
					<span class="name">{entry.name}</span>
					<progress max="100" value={entry.percent} aria-label={`${entry.name} progress`}></progress>
					<span class="outcome" role="status">
						<span class="status">{statusText(entry)} · {entry.percent}% of {formatSize(entry.size)}</span>
						{#if entry.rejection !== null}
							<span class="error" data-testid="upload-rejection">{entry.rejection}</span>
						{:else if entry.quota !== null}
							<span class="error" data-testid="upload-quota">{refusalText(entry.quota)}</span>
						{:else if entry.error}
							<span class="error">{entry.error.title}</span>
						{/if}
					</span>
					{#if entry.status === 'uploading'}
						<button type="button" class="button-sm" onclick={() => void queue.pause(entry)}>Pause</button>
					{/if}
					{#if entry.status === 'paused' || entry.status === 'failed'}
						<button type="button" class="button-sm" onclick={() => queue.resume(entry)}>Resume</button>
					{/if}
					{#if entry.status !== 'done' && entry.status !== 'cancelled'}
						<button type="button" class="button-sm button-ghost" onclick={() => void queue.cancel(entry)}>Cancel</button>
					{/if}
				</li>
			{/each}
		</ul>
	</section>
{/if}

<style>
	.uploads {
		margin-top: var(--space-5);
		background: var(--color-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
		box-shadow: var(--shadow-sm);
	}
	header {
		display: flex;
		align-items: center;
		justify-content: space-between;
		padding: var(--space-2) var(--space-3) var(--space-2) var(--space-5);
		border-bottom: 1px solid var(--color-border);
	}
	h2 {
		margin: 0;
		font-size: var(--text-md);
	}
	ul {
		list-style: none;
		margin: 0;
		padding: var(--space-2) var(--space-5);
	}
	li {
		display: grid;
		grid-template-columns: minmax(8rem, 1fr) minmax(6rem, 12rem) auto;
		gap: var(--space-1) var(--space-4);
		align-items: center;
		padding: var(--space-2) 0;
	}
	.outcome {
		display: flex;
		flex-wrap: wrap;
		gap: var(--space-2);
		grid-column: 1 / -1;
		font-size: var(--text-sm);
		color: var(--color-text-muted);
	}
	li > button {
		justify-self: end;
	}
	.name {
		font-weight: 600;
		overflow-wrap: anywhere;
	}
	progress {
		width: 100%;
		height: 0.375rem;
		accent-color: var(--color-accent);
	}
	.error {
		color: var(--color-danger);
	}
</style>
