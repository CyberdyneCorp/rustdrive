<script lang="ts">
	import { pickedFromInput } from '$lib/models/upload/pickedFile';
	import type { PublicUploadVM, UploadItem } from '$lib/viewmodels/public/PublicUploadVM.svelte';
	import { formatDate, formatSize } from '../drive/driveFormat';
	import { droppedFiles } from '../upload/uploadDrop';
	import { describeLimits, describeViolation } from './publicUploadText';

	/**
	 * A file request's page: what is asked for, the uploader's name (anonymous visitors), an upload
	 * area, and this session's own uploads with their receipts. Never the folder's contents.
	 */
	let { vm }: { vm: PublicUploadVM } = $props();

	let dragging = $state(false);
	const nameErrorId = $props.id();

	function choose(input: HTMLInputElement) {
		vm.add(pickedFromInput(input.files ?? []).map((picked) => picked.file));
		input.value = '';
	}

	async function drop(event: DragEvent) {
		event.preventDefault();
		dragging = false;
		const picked = await droppedFiles(event.dataTransfer);
		vm.add(picked.map((entry) => entry.file));
	}

	function statusText(item: UploadItem): string {
		if (item.violation) return describeViolation(item.violation);
		if (item.status === 'failed') return item.failure ?? 'The upload failed.';
		if (item.status === 'done' && item.receipt) return `Received ${formatDate(item.receipt.receivedAt)}, receipt ${item.receipt.id}`;
		return item.status === 'uploading' ? 'Uploading…' : 'Waiting…';
	}
	import Icon from '../ui/Icon.svelte';
</script>

{#if vm.signingIn}
	<p role="status">This request needs you to sign in. Taking you to sign in…</p>
{:else if vm.request}
	{@const request = vm.request}
	{@const limits = describeLimits(request)}
	<section class="request card" data-testid="file-request">
		<h1>{request.title}</h1>
		{#if request.instructions}<p class="instructions">{request.instructions}</p>{/if}
		{#if limits.length > 0}
			<ul class="limits" aria-label="Limits">
				{#each limits as line (line)}<li>{line}</li>{/each}
			</ul>
		{/if}

		{#if !vm.signedIn}
			<label class="name">
				Your name
				<input
					bind:value={vm.uploaderName}
					autocomplete="name"
					aria-invalid={vm.nameMissing}
					aria-describedby={vm.nameMissing ? nameErrorId : undefined}
				/>
			</label>
			{#if vm.nameMissing}
				<p id={nameErrorId} class="error" role="alert">Enter your name before you add files.</p>
			{/if}
		{/if}

		<div
			class="drop"
			class:dragging
			role="region"
			aria-label="Upload area"
			ondragover={(event) => {
				event.preventDefault();
				dragging = true;
			}}
			ondragleave={() => (dragging = false)}
			ondrop={(event) => void drop(event)}
		>
			<span class="art"><Icon name="upload" size={24} /></span>
			<p>Drop files here, or</p>
			<label class="pick button button-primary">
				Choose files
				<input class="visually-hidden" type="file" multiple onchange={(event) => choose(event.currentTarget)} />
			</label>
		</div>

		{#if vm.items.length > 0}
			<h2>Your uploads</h2>
			<ul class="uploads" aria-live="polite">
				{#each vm.items as item (item.id)}
					<li data-testid="upload" data-status={item.status}>
						<span class="file">{item.name} ({formatSize(item.size)})</span>
						{#if item.status === 'uploading'}
							<progress aria-label={`Uploading ${item.name}`}></progress>
						{/if}
						<span class:error={item.status === 'failed' || item.status === 'rejected'}>{statusText(item)}</span>
						{#if item.status === 'failed'}
							<button type="button" class="button-sm" aria-label={`Retry ${item.name}`} onclick={() => vm.retry(item)}>Retry</button>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}
	</section>
{/if}

<style>
	.request {
		padding: var(--space-6) var(--space-7);
	}
	h1 {
		margin-bottom: var(--space-2);
	}
	.instructions {
		white-space: pre-wrap;
		color: var(--color-text-muted);
	}
	.limits {
		margin: var(--space-3) 0;
		padding-left: var(--space-5);
		font-size: var(--text-sm);
		color: var(--color-text-muted);
	}
	.name {
		display: flex;
		flex-direction: column;
		gap: var(--space-1);
		max-width: 22rem;
		margin: var(--space-4) 0;
		font-size: var(--text-sm);
		font-weight: 550;
		color: var(--color-text-muted);
	}
	.drop {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: var(--space-2);
		margin: var(--space-4) 0;
		padding: var(--space-7) var(--space-4);
		text-align: center;
		border: 2px dashed var(--color-border-strong);
		border-radius: var(--radius-lg);
		background: var(--color-bg);
		transition:
			border-color var(--duration) ease,
			background-color var(--duration) ease;
	}
	.drop p {
		margin: 0;
		color: var(--color-text-muted);
	}
	.drop.dragging {
		border-color: var(--color-accent);
		background: var(--color-accent-soft);
	}
	.art {
		display: grid;
		place-items: center;
		width: 3rem;
		height: 3rem;
		border-radius: 50%;
		color: var(--color-accent);
		background: var(--color-accent-soft);
	}
	.pick {
		position: relative;
	}
	.pick:focus-within {
		outline: 2px solid var(--color-accent);
		outline-offset: 2px;
	}
	h2 {
		margin: var(--space-5) 0 var(--space-2);
		font-size: var(--text-md);
	}
	.uploads {
		list-style: none;
		padding: 0;
		margin: 0;
	}
	.uploads li {
		display: flex;
		flex-wrap: wrap;
		gap: var(--space-3);
		align-items: center;
		padding: var(--space-2) 0;
		border-bottom: 1px solid var(--color-border);
	}
	.file {
		flex: 1;
		font-weight: 550;
		overflow-wrap: anywhere;
	}
	progress {
		accent-color: var(--color-accent);
	}
	.error {
		color: var(--color-danger);
	}
</style>
