<script lang="ts">
	import type { StorageStatusVM } from '$lib/viewmodels/storage/StorageStatusVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import ArchiveDialog from './ArchiveDialog.svelte';
	import ArweaveArchives from './ArweaveArchives.svelte';
	import IpfsPins from './IpfsPins.svelte';
	import Button from '../ui/Button.svelte';
	import Panel from '../ui/Panel.svelte';

	/** A file's storage state with the pin, unpin and archive actions the caller may use. */
	let { vm, onClose }: { vm: StorageStatusVM; onClose?: () => void } = $props();
</script>

<Panel as="section" label="Storage" title="Storage" icon="storage" {onClose}>
	<div class="storage" data-file-id={vm.fileId}>
	<ErrorPanel presenter={vm.errors} />

	{#if vm.notFound}
		<p>This file is not available.</p>
	{:else if vm.storage}
		<p data-testid="rustfs">
			{#if vm.shredded}
				Key destroyed: the stored copies can no longer be decrypted.
			{:else}
				Stored in Rustdrive{vm.storage.rustfs.present ? '' : ' (current version missing)'}.
			{/if}
		</p>

		<h3>IPFS</h3>
		<IpfsPins pins={vm.storage.ipfs} copied={vm.copied} onCopy={(cid) => void vm.copy(cid)} />
		{#if vm.showPin}
			<Button size="sm" icon="plus" onclick={() => void vm.pin()} disabled={vm.writing}>Pin to IPFS</Button>
		{/if}
		{#if vm.showUnpin}
			<Button size="sm" onclick={() => void vm.unpin()} disabled={vm.writing}>Unpin</Button>
		{/if}

		<h3>Arweave</h3>
		<ArweaveArchives archives={vm.storage.arweave} />
		{#if vm.showArchive}
			<Button size="sm" icon="archive" onclick={() => void vm.openArchive()}>Archive to Arweave…</Button>
		{/if}
	{/if}

	</div>
</Panel>

{#if vm.archive}
	<ArchiveDialog vm={vm.archive} onClose={() => vm.closeArchive()} />
{/if}

<style>
	.storage {
		min-width: 16rem;
	}
	.storage > p:first-child {
		margin-top: 0;
		color: var(--color-text-muted);
	}
	h3 {
		font-size: var(--text-xs);
		font-weight: 600;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--color-text-muted);
		margin: var(--space-4) 0 var(--space-2);
	}
</style>
