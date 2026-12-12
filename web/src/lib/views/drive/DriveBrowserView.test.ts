/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeUploadService } from '$lib/models/upload/FakeUploadService';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { DriveBrowserVM } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
import { DriveFolderTreeVM } from '$lib/viewmodels/drive/DriveFolderTreeVM.svelte';
import { DriveOperationsVM } from '$lib/viewmodels/drive/DriveOperationsVM.svelte';
import { UploadQueueVM } from '$lib/viewmodels/upload/UploadQueueVM.svelte';
import DriveBrowserView from './DriveBrowserView.svelte';

// The storage panel and the publish dialog wire their own view models from the services.
vi.mock('$lib/di', async () => {
	const { FakeStorageApi } = await import('$lib/models/storage/FakeStorageApi');
	const { FakeSitesApi } = await import('$lib/models/sites/FakeSitesApi');
	const storage = new FakeStorageApi();
	storage.addFile('f1');
	return {
		services: () => ({
			storage,
			sites: new FakeSitesApi(),
			accessKeys: { caller: async () => ({ permissions: [] }) },
			changes: { subscribe: () => () => undefined }
		})
	};
});

async function setup(extra: Record<string, unknown> = {}) {
	const api = new FakeDriveApi();
	const drive = api.addDrive('My Drive');
	const docs = api.addFolder(drive.rootId, 'Docs');
	api.addFile(drive.rootId, 'a.txt', 2048);
	api.addFile(drive.rootId, 'b.txt');
	const browser = new DriveBrowserVM(api, new FakeTimers());
	await browser.open(drive.id);
	const ops = new DriveOperationsVM(api, browser, { download: async () => undefined });
	const uploads = new FakeUploadService();
	const queue = new UploadQueueVM(uploads);
	render(DriveBrowserView, {
		browser,
		ops,
		queue,
		createPicker: () => new DriveFolderTreeVM(api, browser.errors),
		versions: null,
		onOpenVersions: () => undefined,
		onCloseVersions: () => undefined,
		...extra
	});
	return { api, drive, docs, browser, uploads };
}

describe('DriveBrowserView', () => {
	it('lists the folder with links to subfolders, sizes and breadcrumbs', async () => {
		const { drive, docs } = await setup();

		const link = screen.getByRole('link', { name: /Docs/ });
		expect(link.getAttribute('href')).toBe(`/drives/${drive.id}/folders/${docs.id}`);
		expect(screen.getByText('2.0 KB')).toBeInTheDocument();
		expect(within(screen.getByRole('navigation', { name: 'Breadcrumbs' })).getByText('My Drive')).toBeInTheDocument();
		expect(screen.getByRole('link', { name: 'Trash' }).getAttribute('href')).toBe(`/drives/${drive.id}/trash`);
	});

	it('links each file to its preview', async () => {
		const { api, drive } = await setup();
		const file = api.children(drive.rootId).find((f) => f.name === 'a.txt')!;

		const link = screen.getByRole('link', { name: /a\.txt/ });
		expect(link.getAttribute('href')).toBe(`/drives/${drive.id}/files/${file.id}`);
	});

	it('shows a rename conflict and keeps the old name', async () => {
		await setup();
		const row = screen.getByText(/a\.txt/).closest('tr')!;

		await userEvent.click(within(row).getByRole('button', { name: 'More actions for a.txt' }));
		await userEvent.click(within(row).getByRole('menuitem', { name: 'Rename' }));
		const input = within(row).getByLabelText('New name');
		await userEvent.clear(input);
		await userEvent.type(input, 'b.txt');
		await userEvent.click(within(row).getByRole('button', { name: 'Save' }));

		const alert = await screen.findByTestId('operation-failures');
		expect(alert.textContent).toContain('a.txt');
		expect(alert.textContent).toContain('already exists');
		// The form stays open and the list still has the old name.
		expect(within(row).getByLabelText('New name')).toBeInTheDocument();
		await userEvent.click(within(row).getByRole('button', { name: 'Cancel' }));
		expect(within(row).getByText(/a\.txt/)).toBeInTheDocument();
		expect(within(row).queryByText(/b\.txt/)).toBeNull();
	});

	it('selects items and moves them through the folder picker', async () => {
		const { api, docs } = await setup();

		await userEvent.click(screen.getByLabelText('Select a.txt'));
		await userEvent.click(screen.getByLabelText('Select b.txt'));
		expect(screen.getByText('2 selected')).toBeInTheDocument();
		await userEvent.click(screen.getByRole('button', { name: 'Move' }));
		const dialog = screen.getByRole('dialog', { name: 'Move to folder' });
		await userEvent.click(await within(dialog).findByRole('button', { name: 'Docs' }));
		await userEvent.click(within(dialog).getByRole('button', { name: 'Move here' }));

		await vi.waitFor(() => expect(api.children(docs.id)).toHaveLength(2));
		await vi.waitFor(() => expect(screen.queryByText(/a\.txt/)).toBeNull());
	});

	it('switches to grid and sorts by size', async () => {
		const { browser } = await setup();

		await userEvent.click(screen.getByRole('button', { name: 'Grid' }));
		expect(browser.layout).toBe('grid');
		expect(screen.queryByRole('table')).toBeNull();
		await userEvent.click(screen.getByRole('button', { name: 'List' }));
		await userEvent.click(screen.getByRole('button', { name: 'Size' }));
		expect(browser.sort.orderBy).toBe('size');
	});

	it('queues picked files for upload into the open folder', async () => {
		const { drive, uploads } = await setup();
		const input = screen.getByLabelText('Upload files') as HTMLInputElement;

		await userEvent.upload(input, [new File(['x'], 'one.txt'), new File(['y'], 'two.txt')]);

		expect(uploads.started.map((u) => [u.file.name, u.target.parentId])).toEqual([
			['one.txt', drive.rootId],
			['two.txt', drive.rootId]
		]);
		expect(screen.getAllByTestId('upload-entry')).toHaveLength(2);
	});

	it('shows a not-found page', async () => {
		const { browser } = await setup();
		await browser.open('nope');
		expect(await screen.findByTestId('not-found')).toBeInTheDocument();
	});

	it('offers the phase-6 storage panel and publish dialog only when the page wires them', async () => {
		const onOpenStorage = vi.fn();
		const onOpenPublish = vi.fn();
		await setup({ onOpenStorage, onOpenPublish });
		await userEvent.click(screen.getByRole('button', { name: 'More actions for a.txt' }));
		await userEvent.click(screen.getByRole('menuitem', { name: 'Storage of a.txt' }));
		expect(onOpenStorage).toHaveBeenCalledWith(expect.objectContaining({ name: 'a.txt' }));
		await userEvent.click(screen.getByRole('button', { name: 'Publish site' }));
		expect(onOpenPublish).toHaveBeenCalledOnce();
	});

	it('mounts the storage panel and the publish dialog', async () => {
		await setup({ storage: { fileId: 'f1' }, publish: { folderId: 'd1', folderName: 'Docs' } });
		expect(screen.getByRole('region', { name: 'Storage' })).toBeInTheDocument();
		expect(screen.getByRole('dialog', { name: 'Publish Docs' })).toBeInTheDocument();
	});

	it('has no storage or publish actions without them', async () => {
		await setup();
		await userEvent.click(screen.getByRole('button', { name: 'More actions for a.txt' }));
		expect(screen.getByRole('menuitem', { name: 'Rename' })).toBeInTheDocument();
		expect(screen.queryByRole('menuitem', { name: 'Storage of a.txt' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Publish site' })).toBeNull();
	});
});
