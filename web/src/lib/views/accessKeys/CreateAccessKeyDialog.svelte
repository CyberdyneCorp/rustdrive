<script lang="ts">
	import type { AccessKeyKind } from '$lib/models/accessKeys/types';
	import type { AccessKeysVM } from '$lib/viewmodels/accessKeys/AccessKeysVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import Dialog from '../ui/Dialog.svelte';
	import { KIND_LABELS } from './accessKeysText';
	import CreatedSecret from './CreatedSecret.svelte';
	import RootFolderPicker from './RootFolderPicker.svelte';

	/** The create dialog: the form, then the one-time secret. Closing it forgets the secret. */
	let { vm }: { vm: AccessKeysVM } = $props();

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		await vm.create();
	}
</script>

<Dialog title={vm.created ? 'Credential created' : 'New credential'} onClose={() => vm.closeCreate()}>
	<ErrorPanel presenter={vm.errors} />
	{#if vm.created}
		<CreatedSecret created={vm.created} copied={vm.copied} onCopy={() => void vm.copy()} onDone={() => vm.closeCreate()} />
	{:else}
		<form onsubmit={submit} aria-label="Create a credential">
			<fieldset>
				<legend>Kind</legend>
				{#each Object.entries(KIND_LABELS) as [value, label] (value)}
					<label class="inline">
						<input type="radio" name="kind" value={value as AccessKeyKind} bind:group={vm.draft.kind} />
						{label}
					</label>
				{/each}
			</fieldset>
			<label>
				Label
				<input type="text" maxlength="100" autocomplete="off" bind:value={vm.draft.label} />
			</label>
			<label class="inline">
				<input type="checkbox" bind:checked={vm.draft.readOnly} />
				Read-only
			</label>
			<div class="root">
				<span>Root folder: <strong data-testid="draft-root">{vm.draft.root?.name ?? 'All drives'}</strong></span>
				<button type="button" onclick={() => void vm.openPicker()}>Choose folder</button>
				{#if vm.draft.root}
					<button type="button" onclick={() => vm.clearRoot()}>All drives</button>
				{/if}
			</div>
			{#if vm.picker}
				<RootFolderPicker picker={vm.picker} onUse={() => vm.usePickedFolder()} onCancel={() => vm.closePicker()} />
			{/if}
			<label>
				Expires after (days)
				<input type="number" min="1" step="1" bind:value={vm.draft.expiresInDays} />
			</label>
			{#if vm.formError}
				<p class="form-error" role="alert">{vm.formError}</p>
			{/if}
			<button type="submit" class="create" disabled={vm.errors.busy}>Create</button>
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
	fieldset {
		border: none;
		padding: 0;
		margin: 0;
		display: flex;
		gap: 1rem;
	}
	label {
		display: flex;
		flex-direction: column;
	}
	label.inline {
		flex-direction: row;
		gap: 0.25rem;
		align-items: center;
	}
	.root {
		display: flex;
		gap: 0.5rem;
		align-items: center;
		flex-wrap: wrap;
	}
	.create {
		align-self: flex-end;
		min-width: 8rem;
	}
	.form-error {
		color: var(--color-danger);
		margin: 0;
	}
</style>
