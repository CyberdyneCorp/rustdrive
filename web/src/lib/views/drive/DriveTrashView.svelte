<script lang="ts">
	import { resolve } from '$app/paths';
	import type { DriveTrashVM } from '$lib/viewmodels/drive/DriveTrashVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate } from './driveFormat';
	import DriveNotFound from './DriveNotFound.svelte';
	import DriveOperationFailures from './DriveOperationFailures.svelte';

	interface Props {
		vm: DriveTrashVM;
	}

	let { vm }: Props = $props();
	let confirmEmpty = $state(false);
</script>

<ErrorPanel presenter={vm.errors} />

{#if vm.notFound}
	<DriveNotFound />
{:else if vm.drive}
	<section class="trash" aria-label="Trash">
		<h1>Trash of <a href={resolve('/drives/[driveId]', { driveId: vm.drive.id })}>{vm.drive.name}</a></h1>
		<div class="toolbar">
			<button type="button" disabled={vm.busy || vm.selection.size === 0} onclick={() => void vm.restoreSelected()}
				>Restore</button
			>
			{#if vm.canDeletePermanently}
				<button type="button" disabled={vm.busy || vm.selection.size === 0} onclick={() => void vm.deleteSelected()}
					>Delete forever</button
				>
				{#if confirmEmpty}
					<span>Delete everything in the trash for good?</span>
					<button
						type="button"
						onclick={() => {
							confirmEmpty = false;
							void vm.emptyTrash();
						}}>Empty trash</button
					>
					<button type="button" onclick={() => (confirmEmpty = false)}>Cancel</button>
				{:else}
					<button type="button" disabled={vm.items.length === 0} onclick={() => (confirmEmpty = true)}>Empty trash…</button>
				{/if}
			{/if}
		</div>

		<DriveOperationFailures failures={vm.failures} onDismiss={() => vm.dismissFailures()} />

		{#if vm.items.length === 0}
			<p>The trash is empty.</p>
		{:else}
			<ul class="items">
				{#each vm.items as file (file.id)}
					<li>
						<label>
							<input type="checkbox" checked={vm.selection.has(file.id)} onchange={() => vm.selection.toggle(file.id)} />
							<span class="name">{file.name}</span>
						</label>
						{#if file.trashedAt}<span class="when">trashed {formatDate(file.trashedAt)}</span>{/if}
					</li>
				{/each}
			</ul>
			{#if vm.nextPageToken}
				<button type="button" onclick={() => void vm.loadMore()}>Load more</button>
			{/if}
		{/if}
	</section>
{/if}

<style>
	h1 {
		font-size: 1.25rem;
	}
	.toolbar {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		align-items: center;
		margin-bottom: 0.5rem;
	}
	.items {
		list-style: none;
		padding: 0;
	}
	.items li {
		display: flex;
		gap: 1rem;
		padding: 0.25rem 0;
		border-bottom: 1px solid #eee;
	}
	.name {
		overflow-wrap: anywhere;
	}
	.when {
		color: #666;
	}
</style>
