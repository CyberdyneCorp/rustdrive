<script module lang="ts">
	import { services } from '$lib/di';
	import { MoveLog } from '$lib/viewmodels/drive/MoveLog.svelte';
	import { UploadQueueVM } from '$lib/viewmodels/upload/UploadQueueVM.svelte';

	let sharedQueue: UploadQueueVM | null = null;
	/** One log per page load, so a move can still be undone after opening another folder. */
	const moves = new MoveLog();

	/** One upload queue per page load, so uploads keep running while the user browses. */
	function uploadQueue(): UploadQueueVM {
		if (!sharedQueue) {
			sharedQueue = new UploadQueueVM(services().uploads);
			void sharedQueue.restore();
		}
		return sharedQueue;
	}
</script>

<script lang="ts">
	import { untrack } from 'svelte';
	import type { DriveFile } from '$lib/models/drive/types';
	import { browserObjectUrls } from '$lib/models/preview/content';
	import { PUBLISH_SITE } from '$lib/models/sites/types';
	import { DriveBrowserVM } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
	import { DriveDragVM } from '$lib/viewmodels/drive/DriveDragVM';
	import { DriveFolderTreeVM } from '$lib/viewmodels/drive/DriveFolderTreeVM.svelte';
	import { DriveOperationsVM } from '$lib/viewmodels/drive/DriveOperationsVM.svelte';
	import { FileRequestManagerVM } from '$lib/viewmodels/fileRequests/FileRequestManagerVM.svelte';
	import { FileLabelsVM } from '$lib/viewmodels/labels/FileLabelsVM.svelte';
	import { SearchVM } from '$lib/viewmodels/search/SearchVM.svelte';
	import { LinkManagerVM } from '$lib/viewmodels/links/LinkManagerVM.svelte';
	import { ShareDialogVM } from '$lib/viewmodels/share/ShareDialogVM.svelte';
	import { ThumbnailsVM } from '$lib/viewmodels/thumbnails/ThumbnailsVM.svelte';
	import { VersionHistoryVM } from '$lib/viewmodels/versions/VersionHistoryVM.svelte';
	import { browserClipboard } from '../share/browserClipboard';
	import DriveBrowserView from './DriveBrowserView.svelte';

	/** Wires the drive browser screen; the routes only pass the URL parameters. */
	let { driveId, folderId }: { driveId: string; folderId?: string } = $props();

	const app = services();
	const browser = new DriveBrowserVM(app.drives);
	const ops = new DriveOperationsVM(app.drives, browser, app.downloads, moves);
	const queue = uploadQueue();
	const drag = new DriveDragVM(browser, ops, queue);
	const thumbnails = new ThumbnailsVM({ service: app.thumbnails, objectUrls: browserObjectUrls });
	let versions = $state<VersionHistoryVM | null>(null);
	let sharing = $state<{ vm: ShareDialogVM; links: LinkManagerVM } | null>(null);
	let requests = $state<FileRequestManagerVM | null>(null);
	let labels = $state<{ vm: FileLabelsVM; fileName: string } | null>(null);
	let storage = $state<{ fileId: string } | null>(null);
	let publish = $state<{ folderId: string; folderName: string } | null>(null);
	const search = new SearchVM({ search: app.search, labels: app.labels });
	const clipboard = browserClipboard();
	const origin = window.location.origin;
	// Publishing is offered only to holders of drive.site.publish; a failed lookup hides it.
	let canPublish = $state(false);
	app.accessKeys
		.caller()
		.then((caller) => (canPublish = caller.permissions.includes(PUBLISH_SITE)))
		.catch(() => undefined);

	// Open the folder named by the URL, again on every navigation.
	$effect(() => {
		const drive = driveId;
		const folder = folderId;
		untrack(() => {
			search.clear();
			labels = null;
			storage = null;
			publish = null;
			// The folder being left stops asking for thumbnails at once.
			thumbnails.reset();
			void browser.open(drive, folder);
		});
	});
	$effect(() => () => thumbnails.reset());

	$effect(() => untrack(() => browser.follow(app.changes)));

	$effect(() =>
		queue.onUploaded((parentId) => {
			if (parentId === browser.folder?.id) void browser.refresh();
		})
	);

	$effect(() => {
		const panel = versions;
		return panel ? untrack(() => panel.follow(app.changes)) : undefined;
	});

	function openVersions(file: DriveFile) {
		const panel = new VersionHistoryVM({
			versions: app.versions,
			files: app.drives,
			downloader: app.downloads,
			onFileChanged: () => void browser.refresh()
		});
		versions = panel;
		void panel.open(file.id);
	}

	function openShare(file: DriveFile) {
		const links = new LinkManagerVM({ links: app.links, clipboard, origin });
		const vm = new ShareDialogVM({
			sharing: app.sharing,
			files: app.drives,
			me: app.auth.user?.subject ?? null,
			driveAccess: browser.drive?.access,
			// Only managers see, and may list, the node's links: loaded once the dialog knows.
			onManageable: (id) => links.open(id)
		});
		sharing = { vm, links };
		void vm.open(file.id);
	}

	function openLabels(file: DriveFile) {
		const vm = new FileLabelsVM({
			labels: app.labels,
			// The chips in the listing (or the results) show the change.
			onChanged: () => void (search.active ? search.refresh() : browser.refresh())
		});
		labels = { vm, fileName: file.name };
		void vm.open(file.id);
	}

	function openPublish() {
		const folder = browser.folder;
		if (folder) publish = { folderId: folder.id, folderName: folder.name };
	}

	function openRequests() {
		const folder = browser.folder;
		if (!folder) return;
		requests = new FileRequestManagerVM({ requests: app.fileRequests, clipboard, origin });
		void requests.open(folder.id);
	}
</script>

<DriveBrowserView
	{browser}
	{ops}
	{queue}
	{drag}
	createPicker={() => new DriveFolderTreeVM(app.drives, browser.errors)}
	{versions}
	onOpenVersions={openVersions}
	onCloseVersions={() => (versions = null)}
	{sharing}
	onOpenShare={openShare}
	onCloseShare={() => (sharing = null)}
	{requests}
	onOpenRequests={openRequests}
	onCloseRequests={() => (requests = null)}
	{search}
	{labels}
	onOpenLabels={openLabels}
	onCloseLabels={() => (labels = null)}
	{storage}
	onOpenStorage={(file) => (storage = { fileId: file.id })}
	onCloseStorage={() => (storage = null)}
	{publish}
	onOpenPublish={canPublish ? openPublish : undefined}
	onClosePublish={() => (publish = null)}
	{thumbnails}
/>
