<script lang="ts">
	import { resolve } from '$app/paths';
	import type { DriveFile, OrderBy, SortOrder } from '$lib/models/drive/types';
	import type { Layout } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
	import type { DriveSelection } from '$lib/viewmodels/drive/DriveSelection.svelte';
	import LabelChips from '../labels/LabelChips.svelte';
	import EmptyState from '../ui/EmptyState.svelte';
	import { fileIcon, fileType } from '../ui/fileType';
	import Icon from '../ui/Icon.svelte';
	import IconButton from '../ui/IconButton.svelte';
	import type { IconName } from '../ui/icons';
	import Menu, { type MenuItem } from '../ui/Menu.svelte';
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
		emptyHint?: string;
		emptyIcon?: IconName;
	}

	let {
		items,
		layout,
		sort,
		selection,
		onSort,
		actions,
		emptyText = 'This folder is empty.',
		emptyHint = 'Drop files here, or use Upload files.',
		emptyIcon = 'folder'
	}: Props = $props();

	/** The item whose name is being edited. */
	let renamingId = $state<string | null>(null);

	const COLUMNS: Array<{ orderBy: OrderBy; label: string; class: string }> = [
		{ orderBy: 'name', label: 'Name', class: 'col-name' },
		{ orderBy: 'modifiedTime', label: 'Modified', class: 'col-modified' },
		{ orderBy: 'size', label: 'Size', class: 'col-size' }
	];

	function ariaSort(orderBy: OrderBy): 'ascending' | 'descending' | 'none' {
		if (sort.orderBy !== orderBy) return 'none';
		return sort.descending ? 'descending' : 'ascending';
	}

	/** The row actions that live in the "More actions" menu (visual-refresh V3). */
	function menuItems(file: DriveFile): MenuItem[] {
		const entries: MenuItem[] = [{ label: 'Rename', icon: 'edit', onSelect: () => (renamingId = file.id) }];
		if (actions.onLabels) entries.push({ label: 'Labels', name: `Labels of ${file.name}`, icon: 'tag', onSelect: () => actions.onLabels?.(file) });
		if (file.kind !== 'file') return entries;
		entries.push({ label: 'Versions', icon: 'history', onSelect: () => actions.onVersions(file) });
		if (actions.onStorage) entries.push({ label: 'Storage', name: `Storage of ${file.name}`, icon: 'storage', onSelect: () => actions.onStorage?.(file) });
		return entries;
	}

	const allSelected = $derived(items.length > 0 && items.every((item) => selection.has(item.id)));
</script>

{#snippet typeIcon(file: DriveFile, size: number)}
	{@const type = fileType(file)}
	<span class={['type-icon', `type-${type}`]}><Icon name={fileIcon(type)} {size} /></span>
{/snippet}

{#snippet name(file: DriveFile)}
	{#if renamingId === file.id}
		<DriveNameForm
			label="New name"
			submitLabel="Save"
			initial={file.name}
			onSubmit={(value) => actions.onRename(file, value)}
			onCancel={() => (renamingId = null)}
		/>
	{:else}
		<span class="name-line">
			{#if file.kind === 'folder'}
				<a class="item-name" href={resolve('/drives/[driveId]/folders/[folderId]', { driveId: file.driveId, folderId: file.id })}>{file.name}</a>
			{:else if file.kind === 'file'}
				<a class="item-name" href={resolve('/drives/[driveId]/files/[fileId]', { driveId: file.driveId, fileId: file.id })}>{file.name}</a>
			{:else}
				<span class="item-name">{file.name}</span>
			{/if}
			{#if file.labels?.length}<LabelChips labels={file.labels} />{/if}
		</span>
	{/if}
{/snippet}

{#snippet itemActions(file: DriveFile)}
	<span class="star" class:starred={file.starred}>
		<IconButton
			label={file.starred ? `Unstar ${file.name}` : `Star ${file.name}`}
			icon="star"
			filled={file.starred}
			aria-pressed={file.starred}
			onclick={() => actions.onStar(file)}
		/>
	</span>
	<span class="quick">
		<IconButton label={`Share ${file.name}`} icon="share" onclick={() => actions.onShare(file)} />
		{#if file.kind === 'file'}
			<IconButton label="Download" icon="download" onclick={() => actions.onDownload(file)} />
		{/if}
	</span>
	<Menu label={`More actions for ${file.name}`} items={menuItems(file)} />
{/snippet}

{#snippet select(file: DriveFile)}
	<input type="checkbox" aria-label={`Select ${file.name}`} checked={selection.has(file.id)} onchange={() => selection.toggle(file.id)} />
{/snippet}

{#if items.length === 0}
	<div class="surface">
		<EmptyState icon={emptyIcon} title={emptyText} hint={emptyHint} />
	</div>
{:else if layout === 'list'}
	<div class="surface">
		<table class="items">
			<thead>
				<tr>
					<th class="col-select">
						<input
							type="checkbox"
							aria-label="Select all"
							checked={allSelected}
							onchange={() => selection.toggleAll(items.map((item) => item.id))}
						/>
					</th>
					{#each COLUMNS as column (column.orderBy)}
						<th class={column.class} aria-sort={ariaSort(column.orderBy)}>
							<button type="button" class="sort" onclick={() => onSort(column.orderBy)}>
								{column.label}
								{#if sort.orderBy === column.orderBy}
									<span class="sort-mark" class:descending={sort.descending}><Icon name="chevron-down" size={14} /></span>
								{/if}
							</button>
						</th>
					{/each}
					<th class="col-actions"><span class="visually-hidden">Actions</span></th>
				</tr>
			</thead>
			<tbody>
				{#each items as file (file.id)}
					<tr class:selected={selection.has(file.id)}>
						<td class="col-select">{@render select(file)}</td>
						<td class="col-name">
							<span class="name-cell">{@render typeIcon(file, 20)}{@render name(file)}</span>
						</td>
						<td class="col-modified">{formatDate(file.modifiedAt)}</td>
						<td class="col-size">{file.kind === 'file' ? formatSize(file.size) : '—'}</td>
						<td class="col-actions"><span class="actions">{@render itemActions(file)}</span></td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{:else}
	<ul class="grid">
		{#each items as file (file.id)}
			<li class:selected={selection.has(file.id)}>
				<div class="tile-top">
					{@render select(file)}
					{@render typeIcon(file, 32)}
				</div>
				{@render name(file)}
				<span class="meta">{file.kind === 'file' ? formatSize(file.size) : 'Folder'}</span>
				<div class="actions">{@render itemActions(file)}</div>
			</li>
		{/each}
	</ul>
{/if}

<style>
	.surface {
		background: var(--color-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
		box-shadow: var(--shadow-sm);
	}
	.items th {
		padding-top: var(--space-3);
		padding-bottom: var(--space-2);
		white-space: nowrap;
	}
	.items tbody tr {
		transition: background-color var(--duration) ease;
	}
	.items tbody tr:last-child td {
		border-bottom: none;
	}
	.items tbody tr:hover {
		background: var(--color-hover);
	}
	.items tbody tr.selected {
		background: var(--color-selected);
	}
	.col-select {
		width: 2.75rem;
		padding-left: var(--space-4);
		padding-right: 0;
	}
	.col-modified,
	.col-size {
		white-space: nowrap;
		color: var(--color-text-muted);
	}
	td.col-size {
		font-variant-numeric: tabular-nums;
	}
	.col-actions {
		width: 1%;
		padding-right: var(--space-3);
	}
	.sort {
		gap: var(--space-1);
		min-height: auto;
		padding: 0;
		font-size: inherit;
		font-weight: inherit;
		letter-spacing: inherit;
		text-transform: inherit;
		color: inherit;
		background: none;
		border: none;
		box-shadow: none;
	}
	.sort:hover:not(:disabled) {
		color: var(--color-text);
		background: none;
	}
	.sort-mark {
		display: inline-flex;
		transform: rotate(180deg);
	}
	.sort-mark.descending {
		transform: none;
	}
	.name-cell {
		display: flex;
		align-items: center;
		gap: var(--space-3);
		min-width: 0;
	}
	.name-line {
		display: inline-flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--space-1) var(--space-2);
		min-width: 0;
	}
	.item-name {
		font-weight: 550;
		color: var(--color-text);
		overflow-wrap: anywhere;
	}
	a.item-name:hover {
		color: var(--color-accent);
	}
	.type-icon {
		display: inline-grid;
		place-items: center;
		flex: none;
		color: var(--type-color);
	}
	.type-folder {
		--type-color: var(--color-file-folder);
	}
	.type-document {
		--type-color: var(--color-file-document);
	}
	.type-pdf {
		--type-color: var(--color-file-pdf);
	}
	.type-image {
		--type-color: var(--color-file-image);
	}
	.type-audio {
		--type-color: var(--color-file-audio);
	}
	.type-video {
		--type-color: var(--color-file-video);
	}
	.type-archive {
		--type-color: var(--color-file-archive);
	}
	.type-code {
		--type-color: var(--color-file-code);
	}
	.type-other,
	.type-shortcut {
		--type-color: var(--color-file-other);
	}
	.type-folder :global(.icon) {
		fill: color-mix(in srgb, var(--type-color) 22%, transparent);
	}
	.actions {
		display: flex;
		align-items: center;
		justify-content: flex-end;
		gap: 2px;
	}
	.starred :global(.icon-button) {
		color: var(--color-warning);
	}
	@media (hover: hover) {
		.quick,
		.star:not(.starred) {
			display: inline-flex;
			opacity: 0;
			transition: opacity var(--duration) ease;
		}
		tr:hover .quick,
		tr:hover .star,
		tr:focus-within .quick,
		tr:focus-within .star,
		li:hover .quick,
		li:hover .star,
		li:focus-within .quick,
		li:focus-within .star {
			opacity: 1;
		}
	}
	.grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(12rem, 1fr));
		gap: var(--space-4);
		margin: 0;
		padding: 0;
		list-style: none;
	}
	.grid li {
		display: flex;
		flex-direction: column;
		gap: var(--space-2);
		padding: var(--space-3) var(--space-4);
		background: var(--color-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
		box-shadow: var(--shadow-sm);
		overflow-wrap: anywhere;
		transition:
			border-color var(--duration) ease,
			box-shadow var(--duration) ease;
	}
	.grid li:hover {
		border-color: var(--color-border-strong);
		box-shadow: var(--shadow-md);
	}
	.grid li.selected {
		background: var(--color-selected);
		border-color: var(--color-accent);
	}
	.tile-top {
		display: flex;
		align-items: center;
		justify-content: space-between;
		padding-bottom: var(--space-1);
	}
	.meta {
		font-size: var(--text-sm);
		color: var(--color-text-muted);
	}
	.grid .actions {
		justify-content: flex-start;
		margin: 0 calc(-1 * var(--space-2)) calc(-1 * var(--space-1));
	}
	@media (max-width: 900px) {
		.col-modified {
			display: none;
		}
	}
	@media (max-width: 600px) {
		.col-size {
			display: none;
		}
	}
</style>
