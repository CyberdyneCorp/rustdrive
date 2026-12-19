<script lang="ts">
	import { resolve } from '$app/paths';
	import type { DriveFile } from '$lib/models/drive/types';
	import { pickedFromInput, type PickedFile } from '$lib/models/upload/pickedFile';
	import type { DriveBrowserVM } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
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
	import { droppedFiles } from '../upload/uploadDrop';
	import UploadQueue from '../upload/UploadQueue.svelte';
	import VersionHistory from '../versions/VersionHistory.svelte';
	import StoragePanel from '../storage/StoragePanel.svelte';
	import PublishDialog from '../sites/PublishDialog.svelte';
	import DriveBreadcrumbs from './DriveBreadcrumbs.svelte';
	import DriveFolderPicker from './DriveFolderPicker.svelte';
	import DriveFolderTree from './DriveFolderTree.svelte';
	import DriveItems, { type ItemActions } from './DriveItems.svelte';
	import DriveNameForm from './DriveNameForm.svelte';
	import DriveNotFound from './DriveNotFound.svelte';
	import DriveOperationFailures from './DriveOperationFailures.svelte';
	import Button from '../ui/Button.svelte';
	import Dialog from '../ui/Dialog.svelte';
	import Icon from '../ui/Icon.svelte';
	import IconButton from '../ui/IconButton.svelte';
	import { shellSlots } from '../ui/shellSlots.svelte';
	import Spinner from '../ui/Spinner.svelte';

	interface Props {
		browser: DriveBrowserVM;
		ops: DriveOperationsVM;
		queue: UploadQueueVM;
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

	const actions: ItemActions = $derived({
		onRename: (file, name) => ops.rename(file, name),
		onStar: (file) => void ops.toggleStar(file),
		onDownload: (file) => void ops.download(file),
		onVersions: (file) => onOpenVersions(file),
		onShare: (file) => onOpenShare(file),
		onLabels: onOpenLabels,
		onStorage: onOpenStorage
	});

	/** On results, a rename or star goes through the search, which reruns once it succeeded. */
	const searchActions: ItemActions = $derived(
		search
			? {
					...actions,
					onRename: (file, name) => search.afterChange(ops.rename(file, name)),
					onStar: (file) => void search.afterChange(ops.toggleStar(file))
				}
			: actions
	);

	type OpenDialog = { kind: 'none' } | { kind: 'new-folder' } | { kind: 'move' | 'copy'; tree: DriveFolderTreeVM };
	let dialog = $state<OpenDialog>({ kind: 'none' });
	let dragging = $state(false);

	function openPicker(kind: 'move' | 'copy') {
		const tree = createPicker();
		if (browser.breadcrumbs[0]) {
			tree.setRoot(browser.breadcrumbs[0]);
			void tree.expand(tree.root!);
		}
		dialog = { kind, tree };
	}

	async function pick(kind: 'move' | 'copy', folderId: string) {
		dialog = { kind: 'none' };
		await (kind === 'move' ? ops.moveSelected(folderId) : ops.copySelected(folderId));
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

	const canWrite = $derived(browser.drive?.access === 'write' || browser.drive?.access === 'manage');

	function drop(event: DragEvent) {
		event.preventDefault();
		dragging = false;
		upload(droppedFiles(event.dataTransfer));
	}
</script>

{#snippet searchBar()}
	{#if search}<SearchBox vm={search} />{/if}
{/snippet}

{#snippet folderTree()}
	{#if browser.drive && browser.tree.root}
		<ul class="tree">
			<DriveFolderTree tree={browser.tree} node={browser.tree.root} drive={browser.drive} mode="links" isRoot />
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
			class:dragging
			aria-label="Folder contents"
			ondragover={(event) => {
				event.preventDefault();
				dragging = true;
			}}
			ondragleave={() => (dragging = false)}
			ondrop={drop}
		>
			{#if search && !slots}<SearchBox vm={search} />{/if}

			<div class="page-head">
				<div class="where">
					<DriveBreadcrumbs {drive} path={browser.breadcrumbs} />
					{#if browser.errors.busy}<Spinner label="Loading folder" />{/if}
				</div>
				<div class="toolbar">
					<Button icon="folder-plus" onclick={() => (dialog = { kind: 'new-folder' })}>New folder</Button>
					{#if canWrite}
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
						<input class="visually-hidden" type="file" webkitdirectory onchange={(event) => choose(event.currentTarget)} />
					</label>
					<label class="button button-primary upload">
						<Icon name="upload" />
						Upload files
						<input class="visually-hidden" type="file" multiple onchange={(event) => choose(event.currentTarget)} />
					</label>
					<span class="layout" role="group" aria-label="Layout">
						<IconButton label="List" icon="list" aria-pressed={browser.layout === 'list'} onclick={() => browser.setLayout('list')} />
						<IconButton label="Grid" icon="grid" aria-pressed={browser.layout === 'grid'} onclick={() => browser.setLayout('grid')} />
					</span>
				</div>
			</div>

			{#if browser.selection.size > 0 && !search?.active}
				<div class="selection-bar">
					<span class="count">{browser.selection.size} selected</span>
					<Button size="sm" variant="ghost" icon="move" disabled={ops.busy} onclick={() => openPicker('move')}>Move</Button>
					<Button size="sm" variant="ghost" icon="copy" disabled={ops.busy} onclick={() => openPicker('copy')}>Copy</Button>
					<Button size="sm" variant="danger" icon="trash" disabled={ops.busy} onclick={() => void ops.trashSelected()}>Trash</Button>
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
			{:else if dialog.kind === 'move' || dialog.kind === 'copy'}
				{@const kind = dialog.kind}
				<DriveFolderPicker
					tree={dialog.tree}
					{drive}
					title={kind === 'move' ? 'Move to folder' : 'Copy to folder'}
					confirmLabel={kind === 'move' ? 'Move here' : 'Copy here'}
					onConfirm={(folderId) => void pick(kind, folderId)}
					onCancel={() => (dialog = { kind: 'none' })}
				/>
			{/if}

			<DriveOperationFailures failures={ops.failures} onDismiss={() => ops.dismissFailures()} />

			{#if search?.active}
				<SearchResults vm={search} layout={browser.layout} actions={searchActions} />
			{:else}
				<DriveItems
					items={browser.items}
					layout={browser.layout}
					sort={browser.sort}
					selection={browser.selection}
					onSort={(orderBy) => void browser.sortBy(orderBy)}
					emptyHint={canWrite ? 'Drop files here, or use Upload files.' : 'Nothing has been added here yet.'}
					{actions}
					{thumbnails}
				/>
				{#if browser.nextPageToken}
					<div class="more"><Button onclick={() => void browser.loadMore()}>Load more</Button></div>
				{/if}
			{/if}

			<UploadQueue {queue} />
		</section>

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
		border-radius: var(--radius-lg);
		transition: outline-color var(--duration) ease;
		outline: 2px dashed transparent;
		outline-offset: 6px;
	}
	.content.dragging {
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
		margin-bottom: var(--space-3);
		padding: var(--space-2) var(--space-3);
		background: var(--color-accent-soft);
		border: 1px solid color-mix(in srgb, var(--color-accent) 30%, transparent);
		border-radius: var(--radius-md);
	}
	.count {
		margin-right: auto;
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
