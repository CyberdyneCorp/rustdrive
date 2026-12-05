/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import type { DriveFile } from '$lib/models/drive/types';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeUploadService } from '$lib/models/upload/FakeUploadService';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { DriveBrowserVM } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
import { DriveFolderTreeVM } from '$lib/viewmodels/drive/DriveFolderTreeVM.svelte';
import { DriveOperationsVM } from '$lib/viewmodels/drive/DriveOperationsVM.svelte';
import { UploadQueueVM } from '$lib/viewmodels/upload/UploadQueueVM.svelte';
import DriveBrowserView from '../drive/DriveBrowserView.svelte';

describe('sharing entry points in the drive browser', () => {
	it('opens sharing for an item, file requests for the folder, and links to shared with me', async () => {
		const api = new FakeDriveApi();
		const drive = api.addDrive('My Drive');
		const file = api.addFile(drive.rootId, 'a.txt');
		const browser = new DriveBrowserVM(api, new FakeTimers());
		await browser.open(drive.id);
		const onOpenShare = vi.fn<(file: DriveFile) => void>();
		const onOpenRequests = vi.fn();
		render(DriveBrowserView, {
			browser,
			ops: new DriveOperationsVM(api, browser, { download: async () => undefined }),
			queue: new UploadQueueVM(new FakeUploadService()),
			createPicker: () => new DriveFolderTreeVM(api, browser.errors),
			versions: null,
			onOpenVersions: () => undefined,
			onCloseVersions: () => undefined,
			onOpenShare,
			onOpenRequests
		});

		await userEvent.click(screen.getByRole('button', { name: 'Share a.txt' }));
		expect(onOpenShare).toHaveBeenCalledWith(expect.objectContaining({ id: file.id }));

		await userEvent.click(screen.getByRole('button', { name: 'File requests' }));
		expect(onOpenRequests).toHaveBeenCalledOnce();

		expect(screen.getByRole('link', { name: 'Shared with me' })).toHaveAttribute('href', '/shared-with-me');
	});

	it('offers file requests only to users who can write to the drive', async () => {
		const api = new FakeDriveApi();
		const drive = api.addDrive('Team', 'read');
		const browser = new DriveBrowserVM(api, new FakeTimers());
		await browser.open(drive.id);
		render(DriveBrowserView, {
			browser,
			ops: new DriveOperationsVM(api, browser, { download: async () => undefined }),
			queue: new UploadQueueVM(new FakeUploadService()),
			createPicker: () => new DriveFolderTreeVM(api, browser.errors),
			versions: null,
			onOpenVersions: () => undefined,
			onCloseVersions: () => undefined
		});

		expect(screen.getByRole('button', { name: 'New folder' })).toBeInTheDocument();
		expect(screen.queryByRole('button', { name: 'File requests' })).toBeNull();
	});
});
