import type { DriveApi } from '$lib/models/drive/DriveApi';
import { FakeUploadService } from '$lib/models/upload/FakeUploadService';
import type { DriveBrowserVM } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
import { DriveDragVM } from '$lib/viewmodels/drive/DriveDragVM';
import { DriveFolderTreeVM } from '$lib/viewmodels/drive/DriveFolderTreeVM.svelte';
import { DriveOperationsVM } from '$lib/viewmodels/drive/DriveOperationsVM.svelte';
import { UploadQueueVM } from '$lib/viewmodels/upload/UploadQueueVM.svelte';
import { FakeTimers } from './fakeTimers';

/** The props DriveBrowserView needs around `browser`, wired over fakes as DriveBrowserPage does. */
export function driveScreen(api: DriveApi, browser: DriveBrowserVM, uploads = new FakeUploadService(), timers = new FakeTimers()) {
	const ops = new DriveOperationsVM(api, browser, { download: async () => undefined });
	const queue = new UploadQueueVM(uploads);
	return {
		browser,
		ops,
		queue,
		drag: new DriveDragVM(browser, ops, queue, timers),
		createPicker: () => new DriveFolderTreeVM(api, browser.errors),
		versions: null,
		onOpenVersions: () => undefined,
		onCloseVersions: () => undefined
	};
}
