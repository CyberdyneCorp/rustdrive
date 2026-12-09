<script lang="ts">
	import { resolve } from '$app/paths';
	import type { DriveFile, OrderBy, SortOrder } from '$lib/models/drive/types';
	import type { Layout } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
	import type { DriveSelection } from '$lib/viewmodels/drive/DriveSelection.svelte';
	import LabelChips from '../labels/LabelChips.svelte';
	import { formatDate, formatSize } from './driveFormat';
	import DriveNameForm from './DriveNameForm.svelte';

	export interface ItemActions {
		onRename: (file: DriveFile, name: string) => Promise<boolean>;
		onStar: (file: DriveFile) => void;
		onDownload: (file: DriveFile) => void;
		onVersions: (file: DriveFile) => void;
		onShare: (file: DriveFile) => void;
		/** Opens the item's labels for attaching and detaching. */
		onLabels?: (file: DriveFile) => void;
		/** Opens the file's storage panel: IPFS pins and Arweave archives (phase 6). */
		onStorage?: (file: DriveFile) => void;
	}

	interface Props {
		/** Items of any drive: links use each item's own drive (search results span drives). */
		items: DriveFile[];
		layout: Layout;
		sort: SortOrder;
		selection: DriveSelection;
		onSort: (orderBy: OrderBy) => void;
		actions: ItemActions;
		emptyText?: string;
	}

	let { items, layout, sort, selection, onSort, actions, emptyText = 'This folder is empty.' }: Props = $props();

	/** The item whose name is being edited. */
	let renamingId = $state<string | null>(null);

	const COLUMNS: Array<{ orderBy: OrderBy; label: string }> = [
		{ orderBy: 'name', label: 'Name' },
		{ orderBy: 'modifiedTime', label: 'Modified' },
		{ orderBy: 'size', label: 'Size' }
	];

	function ariaSort(orderBy: OrderBy): 'ascending' | 'descending' | 'none' {
		if (sort.orderBy !== orderBy) return 'none';
		return sort.descending ? 'descending' : 'ascending';
	}

	const allSelected = $derived(items.length > 0 && items.every((item) => selection.has(item.id)));
</script>

{#snippet name(file: DriveFile)}
	{#if renamingId === file.id}
		<DriveNameForm
			label="New name"
			submitLabel="Save"
			initial={file.name}
			onSubmit={(value) => actions.onRename(file, value)}
			onCancel={() => (renamingId = null)}
		/>
	{:else if file.kind === 'folder'}
		<a class="item-name" href={resolve('/drives/[driveId]/folders/[folderId]', { driveId: file.driveId, folderId: file.id })}>📁 {file.name}</a>
	{:else if file.kind === 'file'}
		<a class="item-name" href={resolve('/drives/[driveId]/files/[fileId]', { driveId: file.driveId, fileId: file.id })}>📄 {file.name}</a>
	{:else}
		<span class="item-name">↪ {file.name}</span>
	{/if}
	{#if file.labels?.length}<LabelChips labels={file.labels} />{/if}
{/snippet}

{#snippet itemActions(file: DriveFile)}
	<button type="button" aria-pressed={file.starred} aria-label={file.starred ? `Unstar ${file.name}` : `Star ${file.name}`} onclick={() => actions.onStar(file)}
		>{file.starred ? '★' : '☆'}</button
	>
	<button type="button" onclick={() => (renamingId = file.id)}>Rename</button>
	<button type="button" aria-label={`Share ${file.name}`} onclick={() => actions.onShare(file)}>Share</button>
	{#if actions.onLabels}
		<button type="button" aria-label={`Labels of ${file.name}`} onclick={() => actions.onLabels?.(file)}>Labels</button>
	{/if}
	{#if file.kind === 'file'}
		<button type="button" onclick={() => actions.onDownload(file)}>Download</button>
		<button type="button" onclick={() => actions.onVersions(file)}>Versions</button>
		{#if actions.onStorage}
			<button type="button" aria-label={`Storage of ${file.name}`} onclick={() => actions.onStorage?.(file)}>Storage</button>
		{/if}
	{/if}
{/snippet}

{#snippet select(file: DriveFile)}
	<input type="checkbox" aria-label={`Select ${file.name}`} checked={selection.has(file.id)} onchange={() => selection.toggle(file.id)} />
{/snippet}

{#if items.length === 0}
	<p class="empty">{emptyText}</p>
{:else if layout === 'list'}
	<table class="items">
		<thead>
			<tr>
				<th>
					<input
						type="checkbox"
						aria-label="Select all"
						checked={allSelected}
						onchange={() => selection.toggleAll(items.map((item) => item.id))}
					/>
				</th>
				{#each COLUMNS as column (column.orderBy)}
					<th aria-sort={ariaSort(column.orderBy)}>
						<button type="button" onclick={() => onSort(column.orderBy)}>{column.label}</button>
					</th>
				{/each}
				<th><span class="visually-hidden">Actions</span></th>
			</tr>
		</thead>
		<tbody>
			{#each items as file (file.id)}
				<tr class:selected={selection.has(file.id)}>
					<td>{@render select(file)}</td>
					<td>{@render name(file)}</td>
					<td>{formatDate(file.modifiedAt)}</td>
					<td>{file.kind === 'file' ? formatSize(file.size) : ''}</td>
					<td class="actions">{@render itemActions(file)}</td>
				</tr>
			{/each}
		</tbody>
	</table>
{:else}
	<ul class="grid">
		{#each items as file (file.id)}
			<li class:selected={selection.has(file.id)}>
				{@render select(file)}
				{@render name(file)}
				{#if file.kind === 'file'}<span class="size">{formatSize(file.size)}</span>{/if}
				<div class="actions">{@render itemActions(file)}</div>
			</li>
		{/each}
	</ul>
{/if}

<style>
	.items {
		width: 100%;
		border-collapse: collapse;
	}
	.items th,
	.items td {
		text-align: left;
		padding: 0.25rem 0.5rem;
		border-bottom: 1px solid #eee;
	}
	.items th button {
		border: none;
		background: none;
		font-weight: 600;
		cursor: pointer;
	}
	.grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(11rem, 1fr));
		gap: 0.75rem;
		list-style: none;
		padding: 0;
	}
	.grid li {
		border: 1px solid #ddd;
		border-radius: 6px;
		padding: 0.5rem;
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		overflow-wrap: anywhere;
	}
	.selected {
		background: #e8f0fe;
	}
	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem;
	}
	.empty {
		color: #666;
	}
	.visually-hidden {
		position: absolute;
		width: 1px;
		height: 1px;
		overflow: hidden;
		clip-path: inset(50%);
	}
</style>
