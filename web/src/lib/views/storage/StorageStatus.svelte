<script lang="ts">
	import type { StorageStatusVM } from '$lib/viewmodels/storage/StorageStatusVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import ArchiveDialog from './ArchiveDialog.svelte';
	import ArweaveArchives from './ArweaveArchives.svelte';
	import IpfsPins from './IpfsPins.svelte';

	/** A file's storage state with the pin, unpin and archive actions the caller may use. */
	let { vm, onClose }: { vm: StorageStatusVM; onClose?: () => void } = $props();
</script>

<section class="storage" aria-label="Storage" data-file-id={vm.fileId}>
	<h2>Storage</h2>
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
			<button type="button" onclick={() => void vm.pin()} disabled={vm.errors.busy}>Pin to IPFS</button>
		{/if}
		{#if vm.showUnpin}
			<button type="button" onclick={() => void vm.unpin()} disabled={vm.errors.busy}>Unpin</button>
		{/if}

		<h3>Arweave</h3>
		<ArweaveArchives archives={vm.storage.arweave} />
		{#if vm.showArchive}
			<button type="button" onclick={() => void vm.openArchive()}>Archive to Arweave…</button>
		{/if}
	{/if}

	{#if onClose}
		<button type="button" onclick={onClose}>Close</button>
	{/if}
</section>

{#if vm.archive}
	<ArchiveDialog vm={vm.archive} onClose={() => vm.closeArchive()} />
{/if}

<style>
	.storage {
		min-width: 16rem;
	}
	h3 {
		font-size: 1rem;
		margin: 1rem 0 0.25rem;
	}
</style>
