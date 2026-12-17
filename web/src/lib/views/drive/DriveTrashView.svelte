<script lang="ts">
	import { resolve } from '$app/paths';
	import type { DriveTrashVM } from '$lib/viewmodels/drive/DriveTrashVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate } from './driveFormat';
	import DriveNotFound from './DriveNotFound.svelte';
	import DriveOperationFailures from './DriveOperationFailures.svelte';
	import EmptyState from '../ui/EmptyState.svelte';
	import FileTypeIcon from '../ui/FileTypeIcon.svelte';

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
		<header class="page-header">
			<div>
				<h1>Trash of <a href={resolve('/drives/[driveId]', { driveId: vm.drive.id })}>{vm.drive.name}</a></h1>
				<p>Items stay here until they are restored or deleted for good.</p>
			</div>
		<div class="toolbar">
			<button type="button" disabled={vm.busy || vm.selection.size === 0} onclick={() => void vm.restoreSelected()}
				>Restore</button
			>
			{#if vm.canDeletePermanently}
				<button type="button" class="button-danger" disabled={vm.busy || vm.selection.size === 0} onclick={() => void vm.deleteSelected()}
					>Delete forever</button
				>
				{#if confirmEmpty}
					<span class="ask">Delete everything in the trash for good?</span>
					<button
						type="button"
						class="button-danger"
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
		</header>

		{#if vm.kept > 0}
			<div class="callout callout-warning" role="status" data-testid="trash-kept">
				<p>
					{vm.kept === 1 ? '1 item was' : `${vm.kept} items were`} not deleted, because your organization's retention rules keep
					{vm.kept === 1 ? 'it' : 'them'}.
				</p>
				<button type="button" onclick={() => vm.dismissKept()}>Dismiss</button>
			</div>
		{/if}
		<DriveOperationFailures failures={vm.failures} onDismiss={() => vm.dismissFailures()} />

		{#if vm.items.length === 0}
			<div class="table-card">
				<EmptyState icon="trash" title="The trash is empty." hint="Trashed files and folders show up here." />
			</div>
		{:else}
			<ul class="items table-card">
				{#each vm.items as file (file.id)}
					<li>
						<label>
							<input type="checkbox" checked={vm.selection.has(file.id)} onchange={() => vm.selection.toggle(file.id)} />
							<FileTypeIcon {file} />
							<span class="name">{file.name}</span>
						</label>
						{#if file.trashedAt}<span class="when">trashed {formatDate(file.trashedAt)}</span>{/if}
					</li>
				{/each}
			</ul>
			{#if vm.nextPageToken}
				<div class="more"><button type="button" onclick={() => void vm.loadMore()}>Load more</button></div>
			{/if}
		{/if}
	</section>
{/if}

<style>
	h1 a {
		color: inherit;
	}
	h1 a:hover {
		color: var(--color-accent);
	}
	.toolbar {
		display: flex;
		flex-wrap: wrap;
		gap: var(--space-2);
		align-items: center;
	}
	.ask {
		font-weight: 550;
		color: var(--color-danger);
	}
	.items {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.items li {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--space-4);
		padding: var(--space-3) var(--space-5);
		border-bottom: 1px solid var(--color-border);
	}
	.items li:last-child {
		border-bottom: none;
	}
	.items li:hover {
		background: var(--color-hover);
	}
	label {
		display: flex;
		align-items: center;
		gap: var(--space-3);
		min-width: 0;
		cursor: pointer;
	}
	.name {
		font-weight: 550;
		overflow-wrap: anywhere;
	}
	.when {
		flex: none;
		font-size: var(--text-sm);
		color: var(--color-text-muted);
	}
	.more {
		display: flex;
		justify-content: center;
		margin-top: var(--space-4);
	}
</style>
