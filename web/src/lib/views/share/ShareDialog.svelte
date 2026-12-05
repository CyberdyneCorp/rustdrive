<script lang="ts">
	import type { LinkManagerVM } from '$lib/viewmodels/links/LinkManagerVM.svelte';
	import type { ShareDialogVM } from '$lib/viewmodels/share/ShareDialogVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import LinkManager from '../links/LinkManager.svelte';
	import ShareAddForm from './ShareAddForm.svelte';
	import ShareGrantList from './ShareGrantList.svelte';
	import ShareModal from './ShareModal.svelte';
	import ShareTransferForm from './ShareTransferForm.svelte';

	/**
	 * The share dialog of a file or folder. Everyone who can read the node sees its grants; the
	 * controls to share, change, remove, transfer and manage links are only for managers.
	 */
	interface Props {
		vm: ShareDialogVM;
		links: LinkManagerVM;
		onClose: () => void;
	}

	let { vm, links, onClose }: Props = $props();

	const title = $derived(vm.file ? `Share “${vm.file.name}”` : 'Share');
</script>

<ShareModal {title} {onClose}>
	<ErrorPanel presenter={vm.errors} />
	{#if vm.conflict}
		<div class="conflict" role="alert">
			<p>{vm.conflict}</p>
			<button type="button" onclick={() => vm.dismissConflict()}>Dismiss</button>
		</div>
	{/if}
	{#if vm.notFound}
		<p>This item does not exist, or you do not have access to it.</p>
	{:else if vm.file}
		{#if vm.canManage}
			<ShareAddForm {vm} />
		{/if}
		<ShareGrantList {vm} />
		{#if vm.canManage}
			<ShareTransferForm {vm} />
			<LinkManager vm={links} />
		{:else}
			<p class="read-only">Only people who manage this item can change who has access.</p>
		{/if}
	{:else}
		<p role="status">Loading…</p>
	{/if}
</ShareModal>

<style>
	.conflict {
		border: 1px solid #b26a00;
		background: #fff8e1;
		border-radius: 4px;
		padding: 0.5rem 0.75rem;
		margin: 0.75rem 0;
	}
	.conflict p {
		margin: 0 0 0.5rem;
	}
	.read-only {
		color: #555;
		font-size: 0.875rem;
	}
</style>
