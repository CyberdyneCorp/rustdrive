<script module lang="ts">
	import { services } from '$lib/di';
	import { UploadQueueVM } from '$lib/viewmodels/upload/UploadQueueVM.svelte';

	let sharedQueue: UploadQueueVM | null = null;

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
	import { DriveBrowserVM } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
	import { DriveFolderTreeVM } from '$lib/viewmodels/drive/DriveFolderTreeVM.svelte';
	import { DriveOperationsVM } from '$lib/viewmodels/drive/DriveOperationsVM.svelte';
	import { VersionHistoryVM } from '$lib/viewmodels/versions/VersionHistoryVM.svelte';
	import DriveBrowserView from './DriveBrowserView.svelte';

	/** Wires the drive browser screen; the routes only pass the URL parameters. */
	let { driveId, folderId }: { driveId: string; folderId?: string } = $props();

	const app = services();
	const browser = new DriveBrowserVM(app.drives);
	const ops = new DriveOperationsVM(app.drives, browser, app.downloads);
	const queue = uploadQueue();
	let versions = $state<VersionHistoryVM | null>(null);

	// Open the folder named by the URL, again on every navigation.
	$effect(() => {
		const drive = driveId;
		const folder = folderId;
		untrack(() => void browser.open(drive, folder));
	});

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
</script>

<DriveBrowserView
	{browser}
	{ops}
	{queue}
	createPicker={() => new DriveFolderTreeVM(app.drives, browser.errors)}
	{versions}
	onOpenVersions={openVersions}
	onCloseVersions={() => (versions = null)}
/>
