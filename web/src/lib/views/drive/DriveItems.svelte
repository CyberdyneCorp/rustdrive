<script lang="ts" module>
	/** Where and when the keys act on the items (web-selection-and-shortcuts K4). */
	export interface KeyScope {
		/** The element that holds the items and what belongs to them. */
		area: HTMLElement | null;
		/** An operation is running. */
		busy: boolean;
	}
</script>

<script lang="ts">
	import { tick } from 'svelte';
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import type { DriveFile, OrderBy, SortOrder } from '$lib/models/drive/types';
	import type { Layout } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
	import type { DriveDragVM } from '$lib/viewmodels/drive/DriveDragVM';
	import type { DriveSelection } from '$lib/viewmodels/drive/DriveSelection.svelte';
	import type { ThumbnailsVM } from '$lib/viewmodels/thumbnails/ThumbnailsVM.svelte';
	import LabelChips from '../labels/LabelChips.svelte';
	import Thumbnail from '../thumbnails/Thumbnail.svelte';
	import ContextMenu from '../ui/ContextMenu.svelte';
	import { menuAnchor, type OpenMenu } from '../ui/contextMenu';
	import EmptyState from '../ui/EmptyState.svelte';
	import FileTypeIcon from '../ui/FileTypeIcon.svelte';
	import Icon from '../ui/Icon.svelte';
	import IconButton from '../ui/IconButton.svelte';
	import type { IconName } from '../ui/icons';
	import Menu from '../ui/Menu.svelte';
	import { CONTROLS, dragSource, type DragSource } from './dragSource';
	import { formatDate, formatSize, stemLength } from './driveFormat';
	import DriveNameForm from './DriveNameForm.svelte';
	import { dropTarget, type DropTarget } from './dropTarget';
	import { itemMenu, moreActions, selectionMenu, type ItemActions, type ListActions, type SelectionActions } from './itemMenus';
	import { columnsOf, LIST_COLUMNS, stepFrom } from './itemNavigation';
	import { hasCommandKey, isForItems, itemCommand, type ItemCommand } from './shortcuts';

	interface Props {
		/** Items of any drive: links use each item's own drive (search results span drives). */
		items: DriveFile[];
		layout: Layout;
		sort: SortOrder;
		selection: DriveSelection;
		onSort: (orderBy: OrderBy) => void;
		actions: ItemActions;
		/**
		 * The right-click menu of several selected items, and what a key does with the selection.
		 * Without it (search results) clicks and keys select nothing, and each item shows its own menu.
		 */
		selectionActions?: SelectionActions | null;
		/** Dragging items and dropping on folders; without it (search results) there is none. */
		drag?: DriveDragVM | null;
		/** Without it no key acts on the items. */
		keys?: KeyScope | null;
		emptyText?: string;
		emptyHint?: string;
		emptyIcon?: IconName;
		/** Thumbnails for the grid's pictures; without it (and in the list) tiles show icons. */
		thumbnails?: ThumbnailsVM | null;
	}

	let {
		items,
		layout,
		sort,
		selection,
		onSort,
		actions,
		selectionActions = null,
		drag = null,
		keys = null,
		emptyText = 'This folder is empty.',
		emptyHint = 'Drop files here, or use Upload files.',
		emptyIcon = 'folder',
		thumbnails = null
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

	const listActions: ListActions = { onOpen: open, onStartRename: (file) => (renamingId = file.id) };

	function open(file: DriveFile) {
		const { driveId, id } = file;
		if (file.kind === 'folder') void goto(resolve('/drives/[driveId]/folders/[folderId]', { driveId, folderId: id }));
		else void goto(resolve('/drives/[driveId]/files/[fileId]', { driveId, fileId: id }));
	}

	/** The open right-click menu, of an item or the selection. */
	let menu = $state.raw<OpenMenu | null>(null);

	/** On one of several selected items the menu is the selection's (W5). */
	function menuOf(file: DriveFile): Pick<OpenMenu, 'label' | 'items'> {
		if (selectionActions && selection.size > 1 && selection.has(file.id)) {
			return { label: `Actions for ${selection.size} selected items`, items: selectionMenu(selectionActions) };
		}
		return { label: `Actions for ${file.name}`, items: itemMenu(file, actions, listActions) };
	}

	/** For a right-click on a row or tile, and for the Menu key and Shift+F10 in it. */
	function openMenu(event: (MouseEvent | KeyboardEvent) & { currentTarget: HTMLElement }, file: DriveFile) {
		const item = event.currentTarget;
		const anchor = menuAnchor(event);
		if (!anchor) return;
		const focused = document.activeElement;
		const returnFocus = item.contains(focused) ? focused : item.querySelector('a.item-name');
		menu = { ...menuOf(file), anchor, returnFocus: returnFocus as HTMLElement | null };
	}

	function dragOf(file: DriveFile): DragSource | null {
		return drag?.canDrag && renamingId !== file.id ? { drag, file } : null;
	}

	function dropOn(file: DriveFile): DropTarget | null {
		return drag && file.kind === 'folder' ? { drag, folder: file } : null;
	}

	/** Links are draggable by themselves; in a draggable item they must leave that to the item. */
	const linkDraggable = $derived(drag?.canDrag ? false : undefined);

	const ids = $derived(items.map((item) => item.id));

	/** The table body or the grid; its children are the items, in order. */
	let list = $state<HTMLElement | null>(null);

	/** The item the event or the focus is in, or -1. */
	function indexOf(node: Element | null): number {
		return list && node ? [...list.children].findIndex((element) => element.contains(node)) : -1;
	}

	/** Puts the focus on an item's name, or in the form that renames it; false when it is not listed. */
	export function focusItem(id: string): boolean {
		const name = list?.children[ids.indexOf(id)]?.querySelector<HTMLElement>('.item-name, form input');
		name?.focus();
		return !!name;
	}

	/** The item that has the focus, for F2 and Delete. Its checkbox selects, so it does not count (K4). */
	export function focusedId(): string | null {
		const focused = document.activeElement;
		if (focused?.matches('input[type="checkbox"]')) return null;
		return ids[indexOf(focused)] ?? null;
	}

	/** Shift-click must not select the page's text (K1). */
	function onmousedown(event: MouseEvent) {
		if (selectionActions && event.shiftKey && !isControl(event)) event.preventDefault();
	}

	function isControl(event: MouseEvent): boolean {
		return (event.target as Element).closest(CONTROLS) !== null;
	}

	/** A click on a row or tile selects it; its controls, and its name without Shift, keep their own click (K1). */
	function onItemClick(event: MouseEvent, file: DriveFile) {
		if (!selectionActions || isControl(event)) return;
		const onLink = (event.target as Element).closest('a') !== null;
		// Enter on a name also clicks it, with no pointer: Shift+Enter stays the browser's.
		if (onLink && (!event.shiftKey || event.detail === 0)) return;
		event.preventDefault();
		const held = { range: event.shiftKey, add: hasCommandKey(event) };
		// On a narrow screen the first click makes the selection bar taller, which moves the items:
		// the second click of a double-click would select the one above.
		if (event.detail > 1 && !held.range && !held.add) return;
		selection.click(file.id, held, ids);
		// An item just taken out of the selection must not be what the next key acts on.
		if (selection.has(file.id)) focusItem(file.id);
	}

	/** The checkbox was clicked with Shift: its change event does not say so. */
	let checkingRange = false;

	function onCheck(event: Event & { currentTarget: HTMLInputElement }, file: DriveFile) {
		if (checkingRange) selection.selectTo(file.id, ids);
		else selection.toggle(file.id);
		// The browser has flipped the box; in a range it may have to stay as it was.
		event.currentTarget.checked = selection.has(file.id);
		checkingRange = false;
	}

	function columns(): number {
		if (layout === 'list') return LIST_COLUMNS;
		return columnsOf([...list!.children].map((tile) => (tile as HTMLElement).offsetTop));
	}

	/** Moves the focus from the item that has it, or else the one selected last. */
	function step({ step, extend }: Extract<ItemCommand, { kind: 'step' }>) {
		const focused = indexOf(document.activeElement);
		const from = focused >= 0 ? focused : ids.indexOf(selection.last ?? '');
		const to = ids[stepFrom(from, step, ids.length, columns())]!;
		if (extend && selectionActions) selection.extend(ids[from] ?? to, to, ids);
		focusItem(to);
	}

	function rename() {
		const [file, ...others] = selection.actedOn(items, focusedId());
		if (file && others.length === 0) renamingId = file.id;
	}

	function trash() {
		const focused = focusedId();
		if (focused === null || selection.has(focused)) selectionActions?.onTrash();
		else actions.onTrash?.(items.find((item) => item.id === focused)!);
	}

	/** Runs a command; false leaves the key to the browser. */
	function run(command: ItemCommand, repeated: boolean): boolean {
		switch (command.kind) {
			case 'step':
				if (layout === 'list' && (command.step === 'left' || command.step === 'right')) return false;
				step(command);
				return true;
			case 'rename':
				if (!repeated) rename();
				return true;
			default:
				return selectionActions !== null && runOnSelection(command.kind, repeated);
		}
	}

	function runOnSelection(command: 'all' | 'clear' | 'trash', repeated: boolean): boolean {
		if (command === 'all') selection.selectAll(ids);
		else if (command === 'clear') selection.clear();
		// A held key trashes once, not one item after the other.
		else if (!repeated) trash();
		return true;
	}

	function onWindowKey(event: KeyboardEvent) {
		if (!keys || keys.busy || items.length === 0 || !isForItems(event, keys.area)) return;
		const command = itemCommand(event);
		if (command && run(command, event.repeat)) event.preventDefault();
	}

	/** The rename form is done: back to the item's name, unless the user went elsewhere (K5). */
	async function endRename(file: DriveFile) {
		if (renamingId === file.id) renamingId = null;
		await tick();
		if (document.activeElement === document.body && !focusItem(file.id)) keys?.area?.focus();
	}

	const allSelected = $derived(items.length > 0 && ids.every((id) => selection.has(id)));
</script>

<svelte:window onkeydown={onWindowKey} />

{#snippet name(file: DriveFile)}
	{#if renamingId === file.id}
		<DriveNameForm
			label="New name"
			submitLabel="Save"
			initial={file.name}
			onSubmit={(value) => actions.onRename(file, value)}
			preselect={stemLength(file)}
			onCancel={() => void endRename(file)}
		/>
	{:else}
		<span class="name-line">
			{#if file.kind === 'folder'}
				<a class="item-name" draggable={linkDraggable} href={resolve('/drives/[driveId]/folders/[folderId]', { driveId: file.driveId, folderId: file.id })}>{file.name}</a>
			{:else if file.kind === 'file'}
				<a class="item-name" draggable={linkDraggable} href={resolve('/drives/[driveId]/files/[fileId]', { driveId: file.driveId, fileId: file.id })}>{file.name}</a>
			{:else}
				<span class="item-name" tabindex="-1">{file.name}</span>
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
	<Menu label={`More actions for ${file.name}`} items={moreActions(file, actions, listActions)} />
{/snippet}

{#snippet select(file: DriveFile)}
	<input
		type="checkbox"
		aria-label={`Select ${file.name}`}
		checked={selection.has(file.id)}
		onclick={(event) => (checkingRange = event.shiftKey && selectionActions !== null)}
		onchange={(event) => onCheck(event, file)}
	/>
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
							onchange={() => selection.toggleAll(ids)}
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
			<tbody bind:this={list}>
				{#each items as file (file.id)}
					<tr
						class:selected={selection.has(file.id)}
						use:dragSource={dragOf(file)}
						use:dropTarget={dropOn(file)}
						onclick={(event) => onItemClick(event, file)}
						{onmousedown}
						oncontextmenu={(event) => openMenu(event, file)}
						onkeydown={(event) => openMenu(event, file)}
					>
						<td class="col-select">{@render select(file)}</td>
						<td class="col-name">
							<span class="name-cell"><FileTypeIcon {file} />{@render name(file)}</span>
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
	<ul class="grid" bind:this={list}>
		{#each items as file (file.id)}
			<!-- Clicks and the right-click menu are shortcuts: the tile's own controls do the same. -->
			<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
			<li
				class:selected={selection.has(file.id)}
				use:dragSource={dragOf(file)}
				use:dropTarget={dropOn(file)}
				onclick={(event) => onItemClick(event, file)}
				{onmousedown}
				oncontextmenu={(event) => openMenu(event, file)}
				onkeydown={(event) => openMenu(event, file)}
			>
				<div class="tile-top">{@render select(file)}</div>
				<div class="tile-media">
					{#if thumbnails && file.hasThumbnail}
						<Thumbnail {file} {thumbnails} iconSize={40} />
					{:else}
						<FileTypeIcon {file} size={40} />
					{/if}
				</div>
				{@render name(file)}
				<span class="meta">{file.kind === 'file' ? formatSize(file.size) : 'Folder'}</span>
				<div class="actions">{@render itemActions(file)}</div>
			</li>
		{/each}
	</ul>
{/if}

{#if menu}<ContextMenu {menu} onClose={() => (menu = null)} />{/if}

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
		/* Focused by the arrow keys: clear of the top bar, and not at the very edge below. */
		scroll-margin: 7rem 0 3rem;
	}
	a.item-name:hover {
		color: var(--color-accent);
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
	}
	/* The same box for an icon and a picture, so a loading thumbnail moves nothing. */
	.tile-media {
		display: grid;
		place-items: center;
		height: 7.5rem;
		border-radius: var(--radius-md);
		background: var(--color-bg);
		overflow: hidden;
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
