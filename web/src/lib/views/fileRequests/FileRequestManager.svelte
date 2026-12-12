<script lang="ts">
	import {
		EMPTY_FILE_REQUEST_DRAFT,
		type FileRequestDraft,
		type FileRequestManagerVM
	} from '$lib/viewmodels/fileRequests/FileRequestManagerVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate, formatSize } from '../drive/driveFormat';
	import CreatedUrl from '../share/CreatedUrl.svelte';
	import Dialog from '../ui/Dialog.svelte';
	import Badge from '../ui/Badge.svelte';
	import { optionalNumber } from '../share/shareText';

	/** The file requests of a folder: create one (its link shown once), list with uploads, close, delete. */
	interface Props {
		vm: FileRequestManagerVM;
		folderName: string;
		onClose: () => void;
	}

	let { vm, folderName, onClose }: Props = $props();

	let draft = $state<FileRequestDraft>({ ...EMPTY_FILE_REQUEST_DRAFT });

	const STATUS_LABELS = { open: 'Open', closed: 'Closed', expired: 'Expired' } as const;

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		const sent: FileRequestDraft = {
			...draft,
			maxFileMegabytes: optionalNumber(draft.maxFileMegabytes),
			maxFiles: optionalNumber(draft.maxFiles),
			maxTotalMegabytes: optionalNumber(draft.maxTotalMegabytes),
			expiresInDays: optionalNumber(draft.expiresInDays)
		};
		if (await vm.create(sent)) draft = { ...EMPTY_FILE_REQUEST_DRAFT };
	}
</script>

<Dialog title={`File requests for “${folderName}”`} {onClose}>
	<ErrorPanel presenter={vm.errors} />

	{#if vm.createdUrl}
		<CreatedUrl label="Request link" url={vm.createdUrl} copied={vm.copied} onCopy={() => void vm.copy()} onDone={() => vm.forgetCreated()} />
	{/if}

	<form onsubmit={submit} aria-label="Create a file request">
		<label class="wide">Title <input bind:value={draft.title} required /></label>
		<label class="wide">Instructions <textarea bind:value={draft.instructions} rows="2"></textarea></label>
		<label>Largest file (MB) <input type="number" min="0" step="any" bind:value={draft.maxFileMegabytes} /></label>
		<label>Most files <input type="number" min="1" step="1" bind:value={draft.maxFiles} /></label>
		<label>Total size (MB) <input type="number" min="0" step="any" bind:value={draft.maxTotalMegabytes} /></label>
		<label>Expires after (days) <input type="number" min="1" step="1" bind:value={draft.expiresInDays} /></label>
		<label class="wide">
			Allowed types, such as application/pdf, image/* (empty allows any)
			<input bind:value={draft.allowedTypes} />
		</label>
		<label class="check"><input type="checkbox" bind:checked={draft.requireSignIn} /> Uploaders must sign in</label>
		<button type="submit" disabled={vm.errors.busy}>Create request</button>
	</form>
	{#if vm.formError}
		<p class="form-error" role="alert">{vm.formError}</p>
	{/if}

	<h3>Requests</h3>
	{#if vm.requests.length === 0}
		<p class="empty">This folder has no file requests.</p>
	{:else}
		<ul>
			{#each vm.requests as request (request.id)}
				{@const status = vm.status(request)}
				<li data-testid="file-request">
					<strong>{request.title}</strong>
					<Badge tone={status === 'open' ? 'success' : 'neutral'}>{STATUS_LABELS[status]}</Badge>
					<span>{request.uploadCount} uploads, {formatSize(request.totalBytes)}</span>
					{#if request.expiresAt}<span>expires {formatDate(request.expiresAt)}</span>{/if}
					{#if status === 'open'}
						<button type="button" class="button-sm" aria-label={`Close ${request.title}`} onclick={() => void vm.close(request)}>Close</button>
					{/if}
					<button type="button" class="button-sm button-danger" aria-label={`Delete ${request.title}`} onclick={() => void vm.remove(request)}>Delete</button>
				</li>
			{/each}
		</ul>
		{#if vm.nextPageToken}
			<button type="button" onclick={() => void vm.loadMore()}>Load more</button>
		{/if}
	{/if}
</Dialog>

<style>
	form {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		align-items: flex-end;
		margin: 0.75rem 0;
	}
	label {
		display: flex;
		flex-direction: column;
		font-size: 0.875rem;
	}
	label.wide {
		flex-basis: 100%;
	}
	label.check {
		flex-direction: row;
		gap: 0.25rem;
		align-items: center;
	}
	input[type='number'] {
		width: 7rem;
	}
	h3 {
		font-size: 1rem;
	}
	ul {
		list-style: none;
		padding: 0;
	}
	li {
		display: flex;
		flex-wrap: wrap;
		gap: 0.75rem;
		align-items: center;
		padding: 0.25rem 0;
		border-bottom: 1px solid var(--color-border);
	}
	.empty {
		color: var(--color-text-muted);
	}
	.form-error {
		color: var(--color-danger);
	}
</style>
