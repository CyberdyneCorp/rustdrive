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
</script>

{#if vm.signingIn}
	<p role="status">This request needs you to sign in. Taking you to sign in…</p>
{:else if vm.request}
	{@const request = vm.request}
	{@const limits = describeLimits(request)}
	<section data-testid="file-request">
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
			<p>Drop files here, or</p>
			<label class="pick">
				Choose files
				<input type="file" multiple onchange={(event) => choose(event.currentTarget)} />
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
							<button type="button" aria-label={`Retry ${item.name}`} onclick={() => vm.retry(item)}>Retry</button>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}
	</section>
{/if}

<style>
	.instructions {
		white-space: pre-wrap;
	}
	.limits {
		color: #555;
	}
	.name {
		display: flex;
		flex-direction: column;
		max-width: 22rem;
		margin: 0.75rem 0;
	}
	.drop {
		border: 2px dashed #bbb;
		border-radius: 6px;
		padding: 1rem;
		margin: 0.75rem 0;
	}
	.drop.dragging {
		border-color: #1a73e8;
		background: #e8f0fe;
	}
	.uploads {
		list-style: none;
		padding: 0;
	}
	.uploads li {
		display: flex;
		flex-wrap: wrap;
		gap: 0.75rem;
		align-items: center;
		padding: 0.25rem 0;
		border-bottom: 1px solid #eee;
	}
	.file {
		overflow-wrap: anywhere;
	}
	.error {
		color: #c62828;
	}
</style>
