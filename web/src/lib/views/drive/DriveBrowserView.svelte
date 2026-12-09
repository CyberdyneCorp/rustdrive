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
		onClosePublish = noop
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

	type Dialog = { kind: 'none' } | { kind: 'new-folder' } | { kind: 'move' | 'copy'; tree: DriveFolderTreeVM };
	let dialog = $state<Dialog>({ kind: 'none' });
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

	function drop(event: DragEvent) {
		event.preventDefault();
		dragging = false;
		upload(droppedFiles(event.dataTransfer));
	}
</script>

<ErrorPanel presenter={browser.errors} />

{#if browser.notFound}
	<DriveNotFound />
{:else if browser.drive && browser.folder}
	{@const drive = browser.drive}
	<div class="browser">
		<nav class="side" aria-label="Folders">
			{#if browser.tree.root}
				<ul class="tree">
					<DriveFolderTree tree={browser.tree} node={browser.tree.root} {drive} mode="links" isRoot />
				</ul>
			{/if}
			<a href={resolve('/drives/[driveId]/trash', { driveId: drive.id })}>Trash</a>
			<a href={resolve('/shared-with-me')}>Shared with me</a>
		</nav>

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
			{#if search}<SearchBox vm={search} />{/if}
			<DriveBreadcrumbs {drive} path={browser.breadcrumbs} />

			<div class="toolbar">
				<button type="button" onclick={() => (dialog = { kind: 'new-folder' })}>New folder</button>
				{#if drive.access === 'write' || drive.access === 'manage'}
					<!-- Creating a file request needs write on the folder. -->
					<button type="button" onclick={onOpenRequests}>File requests</button>
				{/if}
				{#if onOpenPublish && drive.access === 'manage'}
					<!-- The page passes onOpenPublish only to holders of drive.site.publish. -->
					<button type="button" onclick={onOpenPublish}>Publish site</button>
				{/if}
				<label class="upload">
					Upload files
					<input type="file" multiple onchange={(event) => choose(event.currentTarget)} />
				</label>
				<label class="upload">
					Upload folder
					<input type="file" webkitdirectory onchange={(event) => choose(event.currentTarget)} />
				</label>
				{#if browser.selection.size > 0 && !search?.active}
					<span>{browser.selection.size} selected</span>
					<button type="button" disabled={ops.busy} onclick={() => openPicker('move')}>Move</button>
					<button type="button" disabled={ops.busy} onclick={() => openPicker('copy')}>Copy</button>
					<button type="button" disabled={ops.busy} onclick={() => void ops.trashSelected()}>Trash</button>
				{/if}
				<span class="spacer"></span>
				<button type="button" aria-pressed={browser.layout === 'list'} onclick={() => browser.setLayout('list')}>List</button>
				<button type="button" aria-pressed={browser.layout === 'grid'} onclick={() => browser.setLayout('grid')}>Grid</button>
			</div>

			{#if dialog.kind === 'new-folder'}
				<DriveNameForm
					label="Folder name"
					submitLabel="Create"
					onSubmit={(name) => ops.createFolder(name)}
					onCancel={() => (dialog = { kind: 'none' })}
				/>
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
					{actions}
				/>
				{#if browser.nextPageToken}
					<button type="button" onclick={() => void browser.loadMore()}>Load more</button>
				{/if}
			{/if}

			<UploadQueue {queue} />
		</section>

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
	{#if sharing}
		<ShareDialog vm={sharing.vm} links={sharing.links} onClose={onCloseShare} />
	{/if}
	{#if requests && browser.folder}
		<FileRequestManager vm={requests} folderName={browser.folder.name} onClose={onCloseRequests} />
	{/if}
	{#if publish}
		<PublishDialog folderId={publish.folderId} folderName={publish.folderName} onClose={onClosePublish} />
	{/if}
{/if}

<style>
	.browser {
		display: flex;
		gap: 1rem;
		align-items: flex-start;
	}
	.side {
		min-width: 12rem;
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}
	.tree {
		padding: 0;
		margin: 0;
	}
	.content {
		flex: 1;
		min-width: 0;
	}
	.content.dragging {
		outline: 2px dashed #1a73e8;
	}
	.toolbar {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		align-items: center;
		margin-bottom: 0.5rem;
	}
	.spacer {
		flex: 1;
	}
	.upload input {
		max-width: 14rem;
	}
</style>
