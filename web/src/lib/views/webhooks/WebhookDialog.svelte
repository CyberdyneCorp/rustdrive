<script lang="ts">
	import type { WebhooksVM } from '$lib/viewmodels/webhooks/WebhooksVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import RootFolderPicker from '../accessKeys/RootFolderPicker.svelte';
	import Dialog from '../ui/Dialog.svelte';
	import WebhookSecret from './WebhookSecret.svelte';

	/** The create and edit dialog: the form, then (after a create) the one-time secret. Closing it forgets the secret. */
	let { vm }: { vm: WebhooksVM } = $props();

	const title = $derived(vm.created ? 'Webhook created' : vm.editing ? 'Edit webhook' : 'New webhook');

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		await vm.save();
	}
</script>

<Dialog {title} onClose={() => vm.closeDialog()}>
	<ErrorPanel presenter={vm.errors} />
	{#if vm.created}
		<WebhookSecret secret={vm.created.secret} copied={vm.copied} onCopy={() => void vm.copy()} onDone={() => vm.closeDialog()} />
	{:else}
		<form onsubmit={submit} aria-label={vm.editing ? 'Edit the webhook' : 'Create a webhook'}>
			<label>
				Target URL
				<input type="url" maxlength="2048" autocomplete="off" placeholder="https://hooks.example.com/rustdrive" bind:value={vm.draft.targetUrl} />
			</label>
			<label>
				Event kinds
				<input type="text" autocomplete="off" placeholder="file.created, file.renamed (empty: all)" bind:value={vm.draft.kinds} />
			</label>
			<label>
				MIME types
				<input type="text" autocomplete="off" placeholder="application/pdf (empty: all)" bind:value={vm.draft.mimeTypes} />
			</label>
			<div class="folders">
				<span>Folders:</span>
				{#each vm.draft.folders as folder (folder.id)}
					<span class="folder" data-testid="draft-folder">
						{folder.name}
						<button type="button" aria-label={`Remove ${folder.name}`} onclick={() => vm.removeFolder(folder.id)}>×</button>
					</span>
				{:else}
					<strong>All folders</strong>
				{/each}
				<button type="button" onclick={() => void vm.openPicker()}>Add folder</button>
			</div>
			{#if vm.draft.driveIds.length > 0}
				<p class="hint">Also limited to {vm.draft.driveIds.length} drive(s) set through the API.</p>
			{/if}
			{#if vm.picker}
				<RootFolderPicker picker={vm.picker} onUse={() => vm.usePickedFolder()} onCancel={() => vm.closePicker()} />
			{/if}
			{#if vm.formError}
				<p class="form-error" role="alert">{vm.formError}</p>
			{/if}
			<button type="submit" disabled={vm.errors.busy}>{vm.editing ? 'Save' : 'Create'}</button>
		</form>
	{/if}
</Dialog>

<style>
	form {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		margin-top: 0.75rem;
	}
	label {
		display: flex;
		flex-direction: column;
	}
	.folders {
		display: flex;
		gap: 0.5rem;
		align-items: center;
		flex-wrap: wrap;
	}
	.folder {
		border: 1px solid var(--color-border-strong);
		border-radius: var(--radius-md);
		padding: 0 0.25rem;
	}
	.hint {
		color: var(--color-text-muted);
		margin: 0;
	}
	.form-error {
		color: var(--color-danger);
		margin: 0;
	}
</style>
