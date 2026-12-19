/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { FakeAccessKeysService } from '$lib/models/accessKeys/FakeAccessKeysService';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { PUBLISH_SITE } from '$lib/models/sites/types';
import { FakeThumbnailService } from '$lib/models/thumbnails/FakeThumbnailService';
import { FakeUploadService } from '$lib/models/upload/FakeUploadService';
import DriveBrowserPage from './DriveBrowserPage.svelte';

const world = vi.hoisted(() => ({ services: null as unknown }));
vi.mock('$lib/di', () => ({ services: () => world.services }));

/** Wires the page over fakes; the caller holds `permissions`. */
function wire(permissions: string[]) {
	const drives = new FakeDriveApi();
	const drive = drives.addDrive('My Drive');
	drives.addFile(drive.rootId, 'a.txt');
	const photo = drives.addFile(drive.rootId, 'beach.jpg');
	drives.files.set(photo.id, { ...photo, mimeType: 'image/jpeg', hasThumbnail: true });
	const other = drives.addFolder(drive.rootId, 'Other');
	const thumbnails = new FakeThumbnailService();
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
		changes: { subscribe: () => () => undefined },
		thumbnails
	};
	return { driveId: drive.id, other: other.id, photo: photo.id, thumbnails };
}

describe('DriveBrowserPage', () => {
	it('offers publishing to holders of drive.site.publish', async () => {
		render(DriveBrowserPage, { driveId: wire([PUBLISH_SITE]).driveId });
		expect(await screen.findByRole('button', { name: 'Publish site' })).toBeInTheDocument();
	});

	it('hides publishing from managers without drive.site.publish', async () => {
		render(DriveBrowserPage, { driveId: wire([]).driveId });
		await screen.findByText(/a\.txt/);
		expect(screen.queryByRole('button', { name: 'Publish site' })).toBeNull();
	});

	it('stops the thumbnail requests of a folder the user leaves', async () => {
		const { driveId, other, photo, thumbnails } = wire([]);
		const { rerender } = render(DriveBrowserPage, { driveId });
		await screen.findByText(/beach\.jpg/);
		await userEvent.click(screen.getByRole('button', { name: 'Grid' }));
		// jsdom has no IntersectionObserver: every tile counts as on screen.
		expect(thumbnails.running).toEqual([photo]);

		await rerender({ driveId, folderId: other });

		expect(thumbnails.aborted).toEqual([photo]);
	});
});
