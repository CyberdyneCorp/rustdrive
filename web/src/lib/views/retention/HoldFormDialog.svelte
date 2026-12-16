<script lang="ts">
	import type { HoldDraft } from '$lib/viewmodels/retention/holdDraft';
	import type { LegalHoldsVM } from '$lib/viewmodels/retention/LegalHoldsVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import RootFolderPicker from '../accessKeys/RootFolderPicker.svelte';
	import Button from '../ui/Button.svelte';
	import Dialog from '../ui/Dialog.svelte';

	/** Places a hold, or adds targets to an active one. */
	let { vm, draft }: { vm: LegalHoldsVM; draft: HoldDraft } = $props();

	function submit(event: SubmitEvent) {
		event.preventDefault();
		void vm.saveHold();
	}

	/** Enter in the ID field adds the target; it does not send the form. */
	function onIdKeydown(event: KeyboardEvent) {
		if (event.key !== 'Enter') return;
		event.preventDefault();
		vm.addTyped();
	}
</script>

<Dialog title={draft.hold ? `Add targets to ${draft.hold.name}` : 'Place a hold'} onClose={() => vm.closeDialog()}>
	<ErrorPanel presenter={vm.dialogErrors} />
	<form onsubmit={submit} aria-label={draft.hold ? 'Targets to add' : 'New hold'}>
		{#if !draft.hold}
			<label>
				Name
				<input type="text" autocomplete="off" placeholder="Case 2026-114" bind:value={draft.name} />
			</label>
			<label>
				Reason
				<textarea rows="2" bind:value={draft.reason}></textarea>
			</label>
		{/if}
		<fieldset>
			<legend>Targets</legend>
			<ul>
				{#each draft.targets as target (JSON.stringify(target.on))}
					<li data-testid="draft-target">
						<span>{target.label}</span>
						<Button size="sm" variant="ghost" aria-label={`Remove ${target.label}`} onclick={() => vm.removeTarget(target)}>Remove</Button>
					</li>
				{:else}
					<li>No targets yet.</li>
				{/each}
			</ul>
			<div class="add">
				<label>
					Kind
					<select bind:value={draft.kind}>
						<option value="node">File or folder</option>
						<option value="drive">Drive</option>
						<option value="user">User</option>
					</select>
				</label>
				<label class="id">
					ID
					<input type="text" autocomplete="off" spellcheck="false" aria-describedby="target-hint" bind:value={draft.id} onkeydown={onIdKeydown} />
				</label>
				<Button onclick={() => vm.addTyped()}>Add target</Button>
				<Button onclick={() => void vm.openPicker()}>Choose folder</Button>
			</div>
			<p id="target-hint" class="hint">
				The ID of a file, folder or drive is the last part of the address when it is open. A folder or drive covers
				everything in it, also what is added later. A user covers their personal drive and every version they created.
			</p>
			{#if vm.picker}
				<RootFolderPicker picker={vm.picker} onUse={() => vm.usePickedFolder()} onCancel={() => vm.closePicker()} />
			{/if}
		</fieldset>
		<p class="hint">A hold does not cover comments, annotations, labels or metadata.</p>
		{#if draft.formError}<p class="form-error" role="alert">{draft.formError}</p>{/if}
		<div class="buttons">
			<Button type="submit" variant="primary" disabled={vm.dialogErrors.busy}>{draft.hold ? 'Add to the hold' : 'Place hold'}</Button>
			<Button variant="ghost" onclick={() => vm.closeDialog()}>Cancel</Button>
		</div>
	</form>
</Dialog>

<style>
	form,
	fieldset {
		display: flex;
		flex-direction: column;
		gap: var(--space-3);
	}
	ul {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	li {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--space-3);
		overflow-wrap: anywhere;
	}
	.add {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-end;
		gap: var(--space-2);
	}
	.id {
		flex: 1 1 14rem;
	}
	.hint {
		margin: 0;
		font-size: var(--text-sm);
		color: var(--color-text-muted);
	}
	.form-error {
		margin: 0;
		color: var(--color-danger);
	}
	.buttons {
		display: flex;
		gap: var(--space-2);
	}
</style>
