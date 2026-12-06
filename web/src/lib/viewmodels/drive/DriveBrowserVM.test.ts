import { describe, expect, it, vi } from 'vitest';
import { ChangeFeed } from '$lib/models/changes/ChangeFeed';
import { FakeChangesApi, FakeLiveChangesApi } from '$lib/models/changes/FakeChangesApi';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { ApiError } from '$lib/models/problem';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { DriveBrowserVM } from './DriveBrowserVM.svelte';

function setup() {
	const api = new FakeDriveApi();
	const drive = api.addDrive('My Drive');
	const docs = api.addFolder(drive.rootId, 'Docs');
	const reports = api.addFolder(docs.id, 'Reports');
	api.addFile(reports.id, 'q1.pdf', 300);
	api.addFile(reports.id, 'q2.pdf', 100);
	api.addFolder(reports.id, 'Archive');
	const vm = new DriveBrowserVM(api, new FakeTimers());
	return { api, drive, docs, reports, vm };
}

const names = (vm: DriveBrowserVM) => vm.items.map((item) => item.name);

describe('DriveBrowserVM', () => {
	it("opens a drive's root folder with its tree", async () => {
		const { drive, vm } = setup();

		await vm.open(drive.id);

		expect(vm.drive?.name).toBe('My Drive');
		expect(vm.folder?.id).toBe(drive.rootId);
		expect(names(vm)).toEqual(['Docs']);
		expect(vm.breadcrumbs.map((f) => f.id)).toEqual([drive.rootId]);
		expect(vm.tree.root?.folder.id).toBe(drive.rootId);
		expect(vm.tree.selectedId).toBe(drive.rootId);
		expect(vm.notFound).toBe(false);
	});

	it('opens a nested folder: items folders first, breadcrumbs and the tree revealed', async () => {
		const { drive, docs, reports, vm } = setup();

		await vm.open(drive.id, reports.id);

		expect(names(vm)).toEqual(['Archive', 'q1.pdf', 'q2.pdf']);
		expect(vm.breadcrumbs.map((f) => f.name)).toEqual(['My Drive', 'Docs', 'Reports']);
		const docsNode = vm.tree.root?.children?.find((n) => n.folder.id === docs.id);
		expect(vm.tree.root?.expanded).toBe(true);
		expect(docsNode?.expanded).toBe(true);
		expect(docsNode?.children?.map((n) => n.folder.name)).toEqual(['Reports']);
		expect(vm.tree.selectedId).toBe(reports.id);
	});

	it('sorts on the server and reverses on a second click', async () => {
		const { api, drive, reports, vm } = setup();
		await vm.open(drive.id, reports.id);

		await vm.sortBy('size');
		expect(names(vm)).toEqual(['Archive', 'q2.pdf', 'q1.pdf']);
		await vm.sortBy('size');
		expect(vm.sort).toEqual({ orderBy: 'size', descending: true });
		expect(names(vm)).toEqual(['Archive', 'q1.pdf', 'q2.pdf']);
		expect(api.calls).toContain(`listChildren:${reports.id}:size:true`);
		await vm.sortBy('name');
		expect(vm.sort).toEqual({ orderBy: 'name', descending: false });
	});

	it('pages through a large folder', async () => {
		const { api, drive, reports, vm } = setup();
		api.pageSize = 2;
		await vm.open(drive.id, reports.id);
		expect(names(vm)).toEqual(['Archive', 'q1.pdf']);
		expect(vm.nextPageToken).toBeDefined();

		await vm.loadMore();

		expect(names(vm)).toEqual(['Archive', 'q1.pdf', 'q2.pdf']);
		expect(vm.nextPageToken).toBeUndefined();
	});

	it('switches between list and grid', async () => {
		const { vm } = setup();
		vm.setLayout('grid');
		expect(vm.layout).toBe('grid');
	});

	it('shows not found for a folder the user cannot access, a file, or another drive', async () => {
		const { api, drive, reports, vm } = setup();
		const other = api.addDrive('Shared', 'read', 'shared');
		const file = api.files.get([...api.files.keys()].find((id) => api.files.get(id)?.name === 'q1.pdf')!)!;

		for (const [driveId, folderId] of [
			[drive.id, 'no-such-folder'],
			['no-such-drive', undefined],
			[drive.id, file.id],
			[other.id, reports.id]
		] as const) {
			await vm.open(drive.id, reports.id);
			await vm.open(driveId, folderId);
			expect(vm.notFound).toBe(true);
			expect(vm.items).toEqual([]);
			expect(vm.errors.error).toBeNull();
		}
	});

	it('opens a folder shared with the user in a drive they cannot read, from the shared folder down', async () => {
		const { api, drive, docs, reports, vm } = setup();
		// The API answers 404 for the drive and its root folder; Docs and below are shared.
		api.drives.delete(drive.id);
		api.files.delete(drive.rootId);

		await vm.open(drive.id, reports.id);

		expect(vm.notFound).toBe(false);
		expect(names(vm)).toEqual(['Archive', 'q1.pdf', 'q2.pdf']);
		expect(vm.breadcrumbs.map((f) => f.name)).toEqual(['Docs', 'Reports']);
		expect(vm.drive).toMatchObject({ id: drive.id, name: 'Docs', rootId: docs.id, access: 'read' });
		expect(vm.tree.root?.folder.id).toBe(docs.id);
		expect(vm.tree.selectedId).toBe(reports.id);

		await vm.open(drive.id);
		expect(vm.notFound).toBe(true);
	});

	it('still fails when a parent of a folder in a readable drive cannot be loaded', async () => {
		const { api, drive, reports, vm } = setup();
		api.files.delete(drive.rootId);

		await vm.open(drive.id, reports.id);

		expect(vm.notFound).toBe(true);
	});

	it('keeps the folder on screen when loading fails for another reason', async () => {
		const { api, drive, docs, reports, vm } = setup();
		await vm.open(drive.id, reports.id);
		api.failNext.set('getFile', new ApiError({ status: 503, title: 'Unavailable' }));

		await vm.open(drive.id, docs.id);

		expect(vm.folder?.id).toBe(reports.id);
		expect(vm.errors.error?.title).toBe('Unavailable');
		expect(vm.notFound).toBe(false);
	});

	it('drops the answer of a navigation that a later one superseded', async () => {
		const { api, drive, docs, reports, vm } = setup();

		const getFile = api.getFile.bind(api);
		let release: () => void = () => undefined;
		const held = new Promise<void>((resolve) => (release = resolve));
		let first = true;
		api.getFile = async (id) => {
			if (id === docs.id && first) {
				first = false;
				await held;
			}
			return getFile(id);
		};

		const slow = vm.open(drive.id, docs.id);
		await vm.open(drive.id, reports.id);
		release();
		await slow;

		expect(vm.folder?.id).toBe(reports.id);
	});

	it('clears the selection on navigation but keeps it on refresh', async () => {
		const { api, drive, docs, reports, vm } = setup();
		await vm.open(drive.id, reports.id);
		vm.selection.toggleAll(vm.items.map((i) => i.id));
		const [archive] = vm.items;
		api.files.delete(archive!.id);

		await vm.refresh();
		expect(vm.selection.size).toBe(2);

		await vm.open(drive.id, docs.id);
		expect(vm.selection.size).toBe(0);
	});

	it('reloads when the change feed reports a change in this drive', async () => {
		const { api, drive, reports, vm } = setup();
		await vm.open(drive.id, reports.id);
		const q1 = vm.items.find((i) => i.name === 'q1.pdf')!;
		await api.updateFile(q1.id, { name: 'renamed.pdf' });

		vm.onChanges({ changes: [{ kind: 'file.renamed', at: 'x', fields: {}, driveId: 'other-drive', fileId: q1.id }], resync: false });
		await Promise.resolve();
		expect(names(vm)).toContain('q1.pdf');

		vm.onChanges({ changes: [{ kind: 'file.renamed', at: 'x', fields: {}, driveId: drive.id, fileId: q1.id }], resync: false });
		await vi.waitFor(() => expect(names(vm)).toContain('renamed.pdf'));
	});

	it('keeps loaded pages and their selection when the change feed reloads the list', async () => {
		const { api, drive, reports, vm } = setup();
		api.pageSize = 2;
		await vm.open(drive.id, reports.id);
		await vm.loadMore();
		const q2 = vm.items.find((i) => i.name === 'q2.pdf')!;
		vm.selection.toggle(q2.id);
		api.addFile(reports.id, 'r.txt');
		api.calls.length = 0;

		vm.onChanges({ changes: [{ kind: 'file.created', at: 'x', fields: {}, driveId: drive.id, fileId: 'elsewhere' }], resync: false });

		await vi.waitFor(() => expect(names(vm)).toEqual(['Archive', 'q1.pdf', 'q2.pdf', 'r.txt']));
		expect(vm.selectedItems.map((i) => i.name)).toEqual(['q2.pdf']);
		expect(api.calls.filter((call) => call.startsWith('getDrive') || call.startsWith('getFile'))).toEqual([]);
	});

	it('reloads the breadcrumbs when an ancestor of the open folder changes', async () => {
		const { api, drive, docs, reports, vm } = setup();
		await vm.open(drive.id, reports.id);
		await api.updateFile(docs.id, { name: 'Papers' });

		vm.onChanges({ changes: [{ kind: 'file.renamed', at: 'x', fields: {}, driveId: drive.id, fileId: docs.id }], resync: false });

		await vi.waitFor(() => expect(vm.breadcrumbs.map((f) => f.name)).toEqual(['My Drive', 'Papers', 'Reports']));
	});

	it('drops a list reload that a navigation overtook', async () => {
		const { api, drive, docs, reports, vm } = setup();
		await vm.open(drive.id, reports.id);
		const listChildren = api.listChildren.bind(api);
		let release: () => void = () => undefined;
		const held = new Promise<void>((resolve) => (release = resolve));
		api.listChildren = async (id, options) => {
			if (id === reports.id) await held;
			return listChildren(id, options);
		};

		const refresh = vm.refresh();
		await vm.open(drive.id, docs.id);
		release();
		await refresh;

		expect(vm.folder?.id).toBe(docs.id);
		expect(names(vm)).toEqual(['Reports']);
	});

	it('reloads on a resync', async () => {
		const { api, drive, reports, vm } = setup();
		await vm.open(drive.id, reports.id);
		api.addFile(reports.id, 'new.txt');

		vm.onChanges({ changes: [], resync: true });

		await vi.waitFor(() => expect(names(vm)).toContain('new.txt'));
	});

	it('shows a rename from another session within the polling interval', async () => {
		const { api, drive, reports, vm } = setup();
		const changes = new FakeChangesApi();
		const timers = new FakeTimers();
		const stop = vm.follow(new ChangeFeed(changes, timers, 5_000));
		await vm.open(drive.id, reports.id);
		await vi.waitFor(() => expect(changes.requests).toEqual(['start']));

		// Another session renames a file.
		const q1 = vm.items.find((i) => i.name === 'q1.pdf')!;
		await api.updateFile(q1.id, { name: 'final.pdf' });
		changes.events.push({ kind: 'file.renamed', at: 'x', fields: {}, driveId: drive.id, fileId: q1.id });
		expect(names(vm)).toContain('q1.pdf');

		timers.flush();

		await vi.waitFor(() => expect(names(vm)).toEqual(['Archive', 'final.pdf', 'q2.pdf']));
		stop();
		expect(timers.pending.size).toBe(0);
	});

	it('shows a rename from another session as soon as the live stream delivers it', async () => {
		const { api, drive, reports, vm } = setup();
		const changes = new FakeLiveChangesApi();
		const timers = new FakeTimers();
		const stop = vm.follow(new ChangeFeed(changes, timers, 5_000));
		await vm.open(drive.id, reports.id);
		await vi.waitFor(() => expect(changes.open).toBe(true));

		const q1 = vm.items.find((i) => i.name === 'q1.pdf')!;
		await api.updateFile(q1.id, { name: 'final.pdf' });
		changes.commit({ kind: 'file.renamed', at: 'x', fields: {}, driveId: drive.id, fileId: q1.id });

		// No timer fires: the stream itself brings the change.
		await vi.waitFor(() => expect(names(vm)).toEqual(['Archive', 'final.pdf', 'q2.pdf']));
		expect(changes.requests).toEqual(['start']);
		stop();
		expect(changes.open).toBe(false);
	});
});
