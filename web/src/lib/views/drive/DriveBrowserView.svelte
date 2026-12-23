<script lang="ts">
	import { tick } from 'svelte';
	import { resolve } from '$app/paths';
	import type { DriveFile, FolderTarget } from '$lib/models/drive/types';
	import { pickedFromInput, type PickedFile } from '$lib/models/upload/pickedFile';
	import type { DriveBrowserVM } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
	import type { DriveDragVM } from '$lib/viewmodels/drive/DriveDragVM';
	import type { DriveFolderTreeVM } from '$lib/viewmodels/drive/DriveFolderTreeVM.svelte';
	import type { DriveOperationsVM } from '$lib/viewmodels/drive/DriveOperationsVM.svelte';
	import type { UploadQueueVM } from '$lib/viewmodels/upload/UploadQueueVM.svelte';
	import type { FileRequestManagerVM } from '$lib/viewmodels/fileRequests/FileRequestManagerVM.svelte';
	import type { LinkManagerVM } from '$lib/viewmodels/links/LinkManagerVM.svelte';
	import type { ShareDialogVM } from '$lib/viewmodels/share/ShareDialogVM.svelte';
	import type { VersionHistoryVM } from '$lib/viewmodels/versions/VersionHistoryVM.svelte';
	import type { FileLabelsVM } from '$lib/viewmodels/labels/FileLabelsVM.svelte';
	import type { SearchVM } from '$lib/viewmodels/search/SearchVM.svelte';
	import type { ThumbnailsVM } from '$lib/viewmodels/thumbnails/ThumbnailsVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import LabelsPanel from '../labels/LabelsPanel.svelte';
	import SearchBox from '../search/SearchBox.svelte';
	import SearchResults from '../search/SearchResults.svelte';
	import FileRequestManager from '../fileRequests/FileRequestManager.svelte';
	import ShareDialog from '../share/ShareDialog.svelte';
	import UploadQueue from '../upload/UploadQueue.svelte';
	import VersionHistory from '../versions/VersionHistory.svelte';
	import StoragePanel from '../storage/StoragePanel.svelte';
	import PublishDialog from '../sites/PublishDialog.svelte';
	import DriveBreadcrumbs from './DriveBreadcrumbs.svelte';
	import DriveFolderPicker from './DriveFolderPicker.svelte';
	import DriveFolderTree from './DriveFolderTree.svelte';
	import DriveItems, { type KeyScope } from './DriveItems.svelte';
	import DriveNameForm from './DriveNameForm.svelte';
	import DriveNotFound from './DriveNotFound.svelte';
	import DriveOperationFailures from './DriveOperationFailures.svelte';
	import ShortcutsDialog from './ShortcutsDialog.svelte';
	import { dropTarget, refuseDrag } from './dropTarget';
	import type { ItemActions, SelectionActions } from './itemMenus';
	import { successor } from './itemNavigation';
	import Button from '../ui/Button.svelte';
	import ContextMenu from '../ui/ContextMenu.svelte';
	import { menuAnchor, type OpenMenu } from '../ui/contextMenu';
	import Dialog from '../ui/Dialog.svelte';
	import Icon from '../ui/Icon.svelte';
	import IconButton from '../ui/IconButton.svelte';
	import { shellSlots } from '../ui/shellSlots.svelte';
	import Spinner from '../ui/Spinner.svelte';
	import Toast from '../ui/Toast.svelte';
	import { listedCount, movedMessage } from './driveFormat';

	interface Props {
		browser: DriveBrowserVM;
		ops: DriveOperationsVM;
		queue: UploadQueueVM;
		drag: DriveDragVM;
		/** A fresh folder tree for the move/copy picker. */
		createPicker: () => DriveFolderTreeVM;
		versions: VersionHistoryVM | null;
		onOpenVersions: (file: DriveFile) => void;
		onCloseVersions: () => void;
		/** The open share dialog, if any. */
		sharing?: { vm: ShareDialogVM; links: LinkManagerVM } | null;
		onOpenShare?: (file: DriveFile) => void;
		onCloseShare?: () => void;
		/** The open file-request dialog of the current folder, if any. */
		requests?: FileRequestManagerVM | null;
		onOpenRequests?: () => void;
		onCloseRequests?: () => void;
		/** The search box; while it shows results they replace the folder's items. */
		search?: SearchVM | null;
		/** The open labels panel, if any. */
		labels?: { vm: FileLabelsVM; fileName: string } | null;
		onOpenLabels?: (file: DriveFile) => void;
		onCloseLabels?: () => void;
		/** The open storage panel of a file, if any (phase 6). */
		storage?: { fileId: string } | null;
		onOpenStorage?: (file: DriveFile) => void;
		onCloseStorage?: () => void;
		/** The open publish dialog of the current folder, if any (phase 6). */
		publish?: { folderId: string; folderName: string } | null;
		/** Passed only to holders of drive.site.publish; offered on drives the caller manages. */
		onOpenPublish?: () => void;
		onClosePublish?: () => void;
		/** The open folder's thumbnails, shown in the grid. */
		thumbnails?: ThumbnailsVM | null;
	}

	const noop = () => undefined;
	let {
		browser,
		ops,
		queue,
		drag,
		createPicker,
		versions,
		onOpenVersions,
		onCloseVersions,
		sharing = null,
		onOpenShare = noop,
		onCloseShare = noop,
		requests = null,
		onOpenRequests = noop,
		onCloseRequests = noop,
		search = null,
		labels = null,
		onOpenLabels,
		onCloseLabels = noop,
		storage = null,
		onOpenStorage,
		onCloseStorage = noop,
		publish = null,
		onOpenPublish,
		onClosePublish = noop,
		thumbnails = null
	}: Props = $props();

	/** What search results offer too: an item found there may be of another folder or drive. */
	const commonActions: ItemActions = $derived({
		onRename: (file, name) => ops.rename(file, name),
		onStar: (file) => void ops.toggleStar(file),
		onDownload: (file) => void ops.download(file),
		onVersions: (file) => onOpenVersions(file),
		onShare: (file) => onOpenShare(file),
		onLabels: onOpenLabels,
		onStorage: onOpenStorage
	});

	const actions: ItemActions = $derived({
		...commonActions,
		onMove: (file) => openPicker('move', [file]),
		onCopy: (file) => openPicker('copy', [file]),
		onTrash: (file) => void keepFocus([file], () => ops.trashItems([file]))
	});

	const selectionActions: SelectionActions = {
		onMove: () => openPicker('move'),
		onCopy: () => openPicker('copy'),
		onTrash: () => void keepFocus(browser.selectedItems, () => ops.trashSelected())
	};

	/** On results, a rename or star goes through the search, which reruns once it succeeded. */
	const searchActions: ItemActions = $derived(
		search
			? {
					...commonActions,
					onRename: (file, name) => search.afterChange(ops.rename(file, name)),
					onStar: (file) => void search.afterChange(ops.toggleStar(file))
				}
			: commonActions
	);

	/** Picking the target of a move or copy, of `items` or else the selection. */
	interface Picking {
		kind: 'move' | 'copy';
		tree: DriveFolderTreeVM;
		items?: DriveFile[];
	}
	type OpenDialog = { kind: 'none' } | { kind: 'new-folder' } | { kind: 'shortcuts' } | Picking;
	let dialog = $state<OpenDialog>({ kind: 'none' });

	function openPicker(kind: Picking['kind'], items?: DriveFile[]) {
		const tree = createPicker();
		if (browser.breadcrumbs[0]) {
			tree.setRoot(browser.breadcrumbs[0]);
			void tree.expand(tree.root!);
		}
		dialog = { kind, tree, items };
	}

	function pick({ kind, items }: Picking, folder: FolderTarget) {
		dialog = { kind: 'none' };
		if (kind === 'move') void keepFocus(items ?? browser.selectedItems, () => (items ? ops.moveItems(items, folder) : ops.moveSelected(folder)));
		else void (items ? ops.copyItems(items, folder) : ops.copySelected(folder));
	}

	/**
	 * Runs an operation that takes `files` out of the folder. When the focus went with them, it goes
	 * to the item that took the place, else the one before, else the folder (K5).
	 */
	async function keepFocus(files: DriveFile[], operation: () => Promise<boolean>) {
		const [before, folder] = [browser.items, browser.folder?.id];
		const start = files.find((file) => file.id === itemsView?.focusedId()) ?? files[0];
		settling = true;
		try {
			await operation();
			await tick();
		} finally {
			settling = false;
		}
		if (!start || browser.folder?.id !== folder) return;
		// Not by the list alone: a reload still under way shows the items that are gone.
		const gone = new Set(ops.moved?.items.map(({ file }) => file.id));
		if (!isFocusLost(gone)) return;
		const stays = ({ id }: DriveFile) => !gone.has(id) && browser.items.some((item) => item.id === id);
		const next = successor(before, before.findIndex(({ id }) => id === start.id), stays);
		if (!next || !itemsView?.focusItem(next.id)) content?.focus({ preventScroll: true });
	}

	/** Whether the focus is on the page, the folder, or an item that is about to leave the list. */
	function isFocusLost(gone: ReadonlySet<string>): boolean {
		const active = document.activeElement;
		return active === document.body || active === content || gone.has(itemsView?.focusedId() ?? '');
	}

	function upload(picked: PickedFile[] | Promise<PickedFile[]>) {
		void ops.upload(picked, queue);
	}

	function choose(input: HTMLInputElement) {
		upload(pickedFromInput(input.files ?? []));
		input.value = '';
	}

	// Inside the app shell the search goes to the top bar and the folder tree to the sidebar.
	const slots = shellSlots();
	$effect(() => slots?.fill('search', search ? searchBar : null));
	$effect(() => slots?.fill('folders', shellFolders));

	let content = $state<HTMLElement | null>(null);
	let itemsView = $state<DriveItems | null>(null);
	/** An operation is over, but the focus has not found its place yet: a key would miss its item. */
	let settling = $state(false);
	const keys: KeyScope = $derived({ area: content, busy: ops.busy || settling });
	let filesInput = $state<HTMLInputElement | null>(null);
	let folderInput = $state<HTMLInputElement | null>(null);
	/** The right-click menu of the folder's empty area. */
	let folderMenu = $state.raw<OpenMenu | null>(null);

	/** The space around the items; links and buttons on it keep the browser's menu. */
	function isEmptyArea(target: EventTarget | null): boolean {
		if (!(target instanceof Element) || search?.active) return false;
		return target === content || (target.closest('.items-area') !== null && !target.closest('a, button, input'));
	}

	function openFolderMenu(event: MouseEvent) {
		if (!isEmptyArea(event.target)) return;
		const anchor = menuAnchor(event);
		if (!anchor) return;
		folderMenu = {
			label: 'Folder actions',
			items: [
				{ label: 'New folder', icon: 'folder-plus', onSelect: () => (dialog = { kind: 'new-folder' }) },
				{ label: 'Upload files', icon: 'upload', onSelect: () => filesInput?.click() },
				{ label: 'Upload folder', icon: 'folder', onSelect: () => folderInput?.click() }
			],
			anchor,
			returnFocus: document.activeElement as HTMLElement | null
		};
	}

	function undoMove() {
		void ops.undoMove();
		// The Undo button goes away with its message; the keyboard goes on in the folder.
		content?.focus({ preventScroll: true });
	}
</script>

{#snippet searchBar()}
	{#if search}<SearchBox vm={search} />{/if}
{/snippet}

{#snippet folderTree()}
	{#if browser.drive && browser.tree.root}
		<ul class="tree">
			<DriveFolderTree tree={browser.tree} node={browser.tree.root} drive={browser.drive} mode="links" isRoot {drag} />
		</ul>
	{/if}
{/snippet}

{#snippet shellFolders()}
	{#if browser.drive && browser.tree.root}
		<nav class="shell-folders" aria-label="Folders">
			<p class="group" aria-hidden="true">Folders</p>
			{@render folderTree()}
		</nav>
	{/if}
{/snippet}

<svelte:window ondragover={refuseDrag} ondrop={refuseDrag} />

<ErrorPanel presenter={browser.errors} />

{#if browser.notFound}
	<DriveNotFound />
{:else if browser.drive && browser.folder}
	{@const drive = browser.drive}
	<div class="browser">
		{#if !slots}
			<nav class="side" aria-label="Folders">
				{@render folderTree()}
				<a href={resolve('/drives/[driveId]/trash', { driveId: drive.id })}>Trash</a>
				<a href={resolve('/shared-with-me')}>Shared with me</a>
			</nav>
		{/if}

		<section
			class="content"
			aria-label="Folder contents"
			tabindex="-1"
			bind:this={content}
			use:dropTarget={{ drag, folder: browser.folder }}
			oncontextmenu={openFolderMenu}
		>
			{#if search && !slots}<SearchBox vm={search} />{/if}

			<div class="page-head">
				<div class="where">
					<DriveBreadcrumbs {drive} path={browser.breadcrumbs} {drag} />
					{#if browser.errors.busy}<Spinner label="Loading folder" />{/if}
				</div>
				<div class="toolbar">
					<Button icon="folder-plus" onclick={() => (dialog = { kind: 'new-folder' })}>New folder</Button>
					{#if browser.canWrite}
						<!-- Creating a file request needs write on the folder. -->
						<Button variant="ghost" icon="inbox" onclick={onOpenRequests}>File requests</Button>
					{/if}
					{#if onOpenPublish && drive.access === 'manage'}
						<!-- The page passes onOpenPublish only to holders of drive.site.publish. -->
						<Button variant="ghost" icon="sites" onclick={onOpenPublish}>Publish site</Button>
					{/if}
					<label class="button upload">
						<Icon name="folder" />
						Upload folder
						<input class="visually-hidden" type="file" webkitdirectory bind:this={folderInput} onchange={(event) => choose(event.currentTarget)} />
					</label>
					<label class="button button-primary upload">
						<Icon name="upload" />
						Upload files
						<input class="visually-hidden" type="file" multiple bind:this={filesInput} onchange={(event) => choose(event.currentTarget)} />
					</label>
					<IconButton label="Keyboard shortcuts" icon="keyboard" onclick={() => (dialog = { kind: 'shortcuts' })} />
					<span class="layout" role="group" aria-label="Layout">
						<IconButton label="List" icon="list" aria-pressed={browser.layout === 'list'} onclick={() => browser.setLayout('list')} />
						<IconButton label="Grid" icon="grid" aria-pressed={browser.layout === 'grid'} onclick={() => browser.setLayout('grid')} />
					</span>
				</div>
			</div>

			{#if browser.items.length > 0 && !search?.active}
				<!-- Always there, at one height: selecting the first item must not move the items. -->
				<div class="selection-bar" class:active={browser.selection.size > 0}>
					{#if browser.selection.size > 0}
						<span class="count">{browser.selection.size} selected</span>
						<Button size="sm" variant="ghost" icon="move" disabled={ops.busy} onclick={selectionActions.onMove}>Move</Button>
						<Button size="sm" variant="ghost" icon="copy" disabled={ops.busy} onclick={selectionActions.onCopy}>Copy</Button>
						<Button size="sm" variant="danger" icon="trash" disabled={ops.busy} onclick={selectionActions.onTrash}>Trash</Button>
					{:else}
						<span class="count">{listedCount(browser.items.length, !!browser.nextPageToken)}</span>
					{/if}
				</div>
			{/if}

			{#if dialog.kind === 'new-folder'}
				<Dialog title="New folder" onClose={() => (dialog = { kind: 'none' })}>
					<DriveNameForm
						label="Folder name"
						submitLabel="Create"
						onSubmit={(name) => ops.createFolder(name)}
						onCancel={() => (dialog = { kind: 'none' })}
					/>
				</Dialog>
			{:else if dialog.kind === 'shortcuts'}
				<ShortcutsDialog onClose={() => (dialog = { kind: 'none' })} />
			{:else if dialog.kind === 'move' || dialog.kind === 'copy'}
				{@const picking = dialog}
				<DriveFolderPicker
					tree={dialog.tree}
					{drive}
					title={picking.kind === 'move' ? 'Move to folder' : 'Copy to folder'}
					confirmLabel={picking.kind === 'move' ? 'Move here' : 'Copy here'}
					onConfirm={(folder) => pick(picking, folder)}
					onCancel={() => (dialog = { kind: 'none' })}
				/>
			{/if}

			<DriveOperationFailures failures={ops.failures} onDismiss={() => ops.dismissFailures()} />

			{#if search?.active}
				<SearchResults vm={search} layout={browser.layout} actions={searchActions} {keys} />
			{:else}
				<div class="items-area">
					<DriveItems
						bind:this={itemsView}
						items={browser.items}
						layout={browser.layout}
						sort={browser.sort}
						selection={browser.selection}
						onSort={(orderBy) => void browser.sortBy(orderBy)}
						emptyHint={browser.canWrite ? 'Drop files here, or use Upload files.' : 'Nothing has been added here yet.'}
						{actions}
						{selectionActions}
						{drag}
						{keys}
						{thumbnails}
					/>
				</div>
				{#if browser.nextPageToken}
					<div class="more"><Button onclick={() => void browser.loadMore()}>Load more</Button></div>
				{/if}
			{/if}

			<UploadQueue {queue} />
		</section>
		{#if folderMenu}<ContextMenu menu={folderMenu} onClose={() => (folderMenu = null)} />{/if}

		{#if versions || labels || storage}
			<div class="panels">
				{#if versions}
					<VersionHistory vm={versions} onClose={onCloseVersions} />
				{/if}
				{#if labels}
					<LabelsPanel vm={labels.vm} fileName={labels.fileName} onClose={onCloseLabels} />
				{/if}
				{#if storage}
					<StoragePanel fileId={storage.fileId} onClose={onCloseStorage} />
				{/if}
			</div>
		{/if}
	</div>
	{#if ops.moved}
		<Toast
			tone="success"
			message={movedMessage(ops.moved)}
			action={{ label: 'Undo', onSelect: undoMove }}
			onDismiss={() => ops.dismissMoved()}
		/>
	{/if}
	{#if sharing}
		<ShareDialog vm={sharing.vm} links={sharing.links} onClose={onCloseShare} />
	{/if}
	{#if requests && browser.folder}
		<FileRequestManager vm={requests} folderName={browser.folder.name} onClose={onCloseRequests} />
	{/if}
	{#if publish}
		<PublishDialog folderId={publish.folderId} folderName={publish.folderName} onClose={onClosePublish} />
	{/if}
{:else if browser.errors.busy}
	<div class="loading"><Spinner label="Loading folder" showLabel /></div>
{/if}

<style>
	.browser {
		display: flex;
		gap: var(--space-6);
		align-items: flex-start;
	}
	.side {
		flex: 0 0 13rem;
		display: flex;
		flex-direction: column;
		gap: var(--space-2);
	}
	.tree {
		padding: 0;
		margin: 0;
	}
	.group {
		margin: 0 0 var(--space-1);
		padding: 0 var(--space-3);
		font-size: var(--text-xs);
		font-weight: 600;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--color-text-muted);
	}
	.content {
		flex: 1;
		min-width: 0;
		/* A short list leaves room below it to drop files and to right-click. */
		min-height: 70dvh;
		border-radius: var(--radius-lg);
		transition: outline-color var(--duration) ease;
		outline: 2px dashed transparent;
		outline-offset: 6px;
	}
	.content:global([data-drop-over]) {
		outline-color: var(--color-accent);
	}
	.page-head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: var(--space-3) var(--space-4);
		margin-bottom: var(--space-4);
	}
	.where {
		display: flex;
		align-items: center;
		gap: var(--space-3);
		min-width: 0;
	}
	.toolbar {
		display: flex;
		flex-wrap: wrap;
		gap: var(--space-2);
		align-items: center;
	}
	.upload {
		position: relative;
	}
	.upload:focus-within {
		outline: 2px solid var(--color-accent);
		outline-offset: 2px;
	}
	.layout {
		display: inline-flex;
		gap: 2px;
		padding: 2px;
		margin-left: var(--space-1);
		background: var(--color-surface-muted);
		border-radius: var(--radius-md);
	}
	.layout :global(.icon-button) {
		width: 2rem;
		min-height: 2rem;
	}
	.layout :global(.icon-button[aria-pressed='true']) {
		background: var(--color-surface);
		box-shadow: var(--shadow-sm);
	}
	.selection-bar {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--space-2);
		min-height: 3rem;
		margin-bottom: var(--space-3);
		padding: var(--space-2) var(--space-3);
		border: 1px solid transparent;
		border-radius: var(--radius-md);
	}
	.selection-bar.active {
		background: var(--color-accent-soft);
		border-color: color-mix(in srgb, var(--color-accent) 30%, transparent);
	}
	.count {
		margin-right: auto;
		color: var(--color-text-muted);
	}
	.active .count {
		font-weight: 600;
		color: var(--color-accent);
	}
	.more {
		display: flex;
		justify-content: center;
		margin-top: var(--space-4);
	}
	.panels {
		flex: 0 0 22rem;
		display: flex;
		flex-direction: column;
		gap: var(--space-4);
		position: sticky;
		top: 5rem;
		max-height: calc(100dvh - 6rem);
		overflow-y: auto;
	}
	.loading {
		display: flex;
		justify-content: center;
		padding: var(--space-8);
	}
	@media (max-width: 1100px) {
		.browser {
			flex-wrap: wrap;
		}
		.panels {
			position: static;
			flex: 1 1 100%;
			max-height: none;
		}
	}
</style>
