<script lang="ts">
	import type { UploadEntry, UploadQueueVM } from '$lib/viewmodels/upload/UploadQueueVM.svelte';
	import { formatSize } from '../drive/driveFormat';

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

	const statusText = (entry: UploadEntry) => (entry.rejection === null ? STATUS_TEXT[entry.status] : 'Rejected by an upload hook');
</script>

{#if queue.entries.length > 0}
	<section class="uploads" aria-label="Uploads">
		<h2>Uploads</h2>
		<ul>
			{#each queue.entries as entry (entry.id)}
				<li data-testid="upload-entry">
					<span class="name">{entry.name}</span>
					<progress max="100" value={entry.percent} aria-label={`${entry.name} progress`}></progress>
					<span class="outcome" role="status">
						<span class="status">{statusText(entry)} · {entry.percent}% of {formatSize(entry.size)}</span>
						{#if entry.rejection !== null}
							<span class="error" data-testid="upload-rejection">{entry.rejection}</span>
						{:else if entry.error}
							<span class="error">{entry.error.title}</span>
						{/if}
					</span>
					{#if entry.status === 'uploading'}
						<button type="button" onclick={() => void queue.pause(entry)}>Pause</button>
					{/if}
					{#if entry.status === 'paused' || entry.status === 'failed'}
						<button type="button" onclick={() => queue.resume(entry)}>Resume</button>
					{/if}
					{#if entry.status !== 'done' && entry.status !== 'cancelled'}
						<button type="button" onclick={() => void queue.cancel(entry)}>Cancel</button>
					{/if}
				</li>
			{/each}
		</ul>
		<button type="button" onclick={() => queue.clearFinished()}>Clear finished</button>
	</section>
{/if}

<style>
	.uploads {
		border-top: 1px solid #ddd;
		margin-top: 1rem;
		padding-top: 0.5rem;
	}
	h2 {
		font-size: 1rem;
	}
	ul {
		list-style: none;
		padding: 0;
	}
	li {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		align-items: center;
		margin-bottom: 0.25rem;
	}
	.outcome {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
	}
	.name {
		font-weight: 600;
		overflow-wrap: anywhere;
	}
	.error {
		color: #c62828;
	}
</style>
