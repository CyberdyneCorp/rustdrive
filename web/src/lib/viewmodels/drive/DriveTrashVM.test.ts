import { describe, expect, it, vi } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import type { Drive } from '$lib/models/drive/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { DriveTrashVM } from './DriveTrashVM.svelte';

async function setup(access: Drive['access'] = 'manage') {
	const api = new FakeDriveApi();
	const drive = api.addDrive('Team', access, 'shared');
	const folder = api.addFolder(drive.rootId, 'Folder');
	for (const name of ['a.txt', 'b.txt']) await api.trashFile(api.addFile(folder.id, name).id);
	const vm = new DriveTrashVM(api, new FakeTimers());
	await vm.open(drive.id);
	return { api, drive, folder, vm };
}

const names = (vm: DriveTrashVM) => vm.items.map((i) => i.name).sort();

describe('DriveTrashVM', () => {
	it('lists the trash and restores the selection', async () => {
		const { api, folder, vm } = await setup();
		expect(names(vm)).toEqual(['a.txt', 'b.txt']);
		vm.selection.toggle(vm.items.find((i) => i.name === 'a.txt')!.id);

		await vm.restoreSelected();

		expect(names(vm)).toEqual(['b.txt']);
		expect(api.children(folder.id).map((f) => f.name)).toEqual(['a.txt']);
		expect(vm.selection.size).toBe(0);
	});

	it('reports a restore that conflicts with a live item', async () => {
		const { api, folder, vm } = await setup();
		api.addFile(folder.id, 'a.txt');
		vm.selection.toggleAll(vm.items.map((i) => i.id));

		await vm.restoreSelected();

		expect(names(vm)).toEqual(['a.txt']);
		expect(vm.failures).toEqual([{ name: 'a.txt', error: expect.objectContaining({ code: 'name_conflict' }) }]);
	});

	it('lets managers delete permanently and empty the trash', async () => {
		const { api, vm } = await setup('manage');
		expect(vm.canDeletePermanently).toBe(true);
		vm.selection.toggle(vm.items[0]!.id);

		await vm.deleteSelected();
		expect(vm.items).toHaveLength(1);

		await vm.emptyTrash();
		expect(vm.items).toEqual([]);
		expect(api.calls.filter((c) => c.startsWith('deleteFile') || c.startsWith('emptyTrash'))).toHaveLength(2);
	});

	it('offers no permanent delete to other members', async () => {
		const { api, vm } = await setup('write');
		expect(vm.canDeletePermanently).toBe(false);
		vm.selection.toggleAll(vm.items.map((i) => i.id));

		await vm.deleteSelected();
		await vm.emptyTrash();

		expect(vm.items).toHaveLength(2);
		expect(api.calls.some((c) => c.startsWith('deleteFile') || c.startsWith('emptyTrash'))).toBe(false);
	});

	it('shows not found for a drive the user cannot access', async () => {
		const { vm } = await setup();
		await vm.open('someone-elses-drive');
		expect(vm.notFound).toBe(true);
		expect(vm.items).toEqual([]);
	});

	it('pages and follows the change feed', async () => {
		const { api, drive, folder, vm } = await setup();
		api.pageSize = 1;
		await vm.open(drive.id);
		await vm.loadMore();
		expect(vm.items).toHaveLength(2);

		await api.trashFile(api.addFile(folder.id, 'c.txt').id);
		vm.onChanges({ changes: [{ kind: 'file.trashed', at: 'x', fields: {}, driveId: drive.id }], resync: false });

		await vi.waitFor(() => expect(vm.items.map((i) => i.name)).toHaveLength(1));
		expect(vm.nextPageToken).toBeDefined();
	});
});
