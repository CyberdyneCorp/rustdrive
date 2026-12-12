<script lang="ts">
	import { formatAr } from '$lib/models/credits/types';
	import type { ArchiveMode } from '$lib/models/storage/types';
	import type { ArchiveDialogVM } from '$lib/viewmodels/storage/ArchiveDialogVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatSize } from '../drive/driveFormat';
	import Dialog from '../ui/Dialog.svelte';

	/**
	 * The Arweave archive dialog: the server's estimate (mode, size, cost, balance, permanence
	 * notice) and the confirm action, the only one that sends the archive request.
	 */
	let { vm, onClose }: { vm: ArchiveDialogVM; onClose: () => void } = $props();

	const MODES: { mode: ArchiveMode; label: string }[] = [
		{ mode: 'full', label: 'Full: the encrypted file' },
		{ mode: 'anchor', label: 'Anchor only: a proof of the file (hash, size, type, time)' }
	];
	const ar = (winston: string) => `${formatAr(winston)} AR`;
</script>

<Dialog title="Archive to Arweave" {onClose}>
	{#if vm.archived}
		<p role="status">Archive requested. It stays pending until the network confirms it.</p>
	{:else}
		<fieldset>
			<legend>What to upload</legend>
			{#each MODES as option (option.mode)}
				<label>
					<input type="radio" name="mode" checked={vm.mode === option.mode}
					disabled={vm.confirming}
					onchange={() => void vm.setMode(option.mode)} />
					{option.label}
				</label>
			{/each}
		</fieldset>

		{#if vm.renewed}
			<p role="status">
				The previous estimate expired or was already used. Check the file's archives for a pending one
				before you confirm this new estimate.
			</p>
		{/if}
		{#if vm.estimate}
			<dl class="estimate" aria-label="Estimate">
				<dt>Mode</dt>
				<dd>{vm.estimate.mode === 'full' ? 'Full' : 'Anchor only'}</dd>
				<dt>Size</dt>
				<dd>{formatSize(vm.estimate.size)}</dd>
				<dt>Cost</dt>
				<dd data-testid="cost">{ar(vm.estimate.cost)}</dd>
				<dt>Balance</dt>
				<dd>{ar(vm.estimate.balance)}</dd>
			</dl>
			<p class="notice" role="note">{vm.estimate.notice}</p>
		{:else if vm.errors.busy}
			<p>Estimating the cost…</p>
		{/if}
		{#if vm.shortfall}
			<p class="shortfall" role="alert">
				Not enough credits: the balance is {ar(vm.shortfall.balance)} and this archive needs {ar(vm.shortfall.required)}.
			</p>
		{/if}
	{/if}

	<ErrorPanel presenter={vm.errors} />

	<div class="actions">
		{#if vm.archived}
			<button type="button" onclick={onClose}>Done</button>
		{:else}
			<button type="button" onclick={onClose}>Cancel</button>
			<button type="button" disabled={!vm.canConfirm} onclick={() => void vm.confirm()}>Archive permanently</button>
		{/if}
	</div>
</Dialog>

<style>
	fieldset {
		border: none;
		padding: 0;
		margin: 1rem 0;
		display: grid;
		gap: 0.25rem;
	}
	.estimate {
		display: grid;
		grid-template-columns: max-content 1fr;
		gap: 0.25rem 1rem;
	}
	dd {
		margin: 0;
	}
	.notice {
		border-left: 3px solid var(--color-warning);
		padding-left: 0.75rem;
	}
	.shortfall {
		color: var(--color-danger);
	}
	.actions {
		display: flex;
		justify-content: flex-end;
		gap: 0.5rem;
	}
</style>
