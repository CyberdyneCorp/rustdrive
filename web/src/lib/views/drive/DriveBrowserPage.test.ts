/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import { FakeAccessKeysService } from '$lib/models/accessKeys/FakeAccessKeysService';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { PUBLISH_SITE } from '$lib/models/sites/types';
import { FakeUploadService } from '$lib/models/upload/FakeUploadService';
import DriveBrowserPage from './DriveBrowserPage.svelte';

const world = vi.hoisted(() => ({ services: null as unknown }));
vi.mock('$lib/di', () => ({ services: () => world.services }));

/** Wires the page over fakes; the caller holds `permissions`. */
function wire(permissions: string[]) {
	const drives = new FakeDriveApi();
	const drive = drives.addDrive('My Drive');
	drives.addFile(drive.rootId, 'a.txt');
	const accessKeys = new FakeAccessKeysService();
	accessKeys.me = { ...accessKeys.me, permissions };
	world.services = {
		auth: { user: { subject: 'ada' } },
		drives,
		accessKeys,
		uploads: new FakeUploadService(),
		downloads: { download: async () => undefined },
		search: {},
		labels: {},
		changes: { subscribe: () => () => undefined }
	};
	return drive.id;
}

describe('DriveBrowserPage', () => {
	it('offers publishing to holders of drive.site.publish', async () => {
		render(DriveBrowserPage, { driveId: wire([PUBLISH_SITE]) });
		expect(await screen.findByRole('button', { name: 'Publish site' })).toBeInTheDocument();
	});

	it('hides publishing from managers without drive.site.publish', async () => {
		render(DriveBrowserPage, { driveId: wire([]) });
		await screen.findByText(/a\.txt/);
		expect(screen.queryByRole('button', { name: 'Publish site' })).toBeNull();
	});
});
