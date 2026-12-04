import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { ApiError } from '$lib/models/problem';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { ErrorPresenterVM } from '../ErrorPresenterVM.svelte';
import { DriveFolderTreeVM, loadChildFolders } from './DriveFolderTreeVM.svelte';
import { DriveListVM } from './DriveListVM.svelte';
import { DriveSelection } from './DriveSelection.svelte';

function setup() {
	const api = new FakeDriveApi();
	const drive = api.addDrive('D');
	const root = api.files.get(drive.rootId)!;
	const a = api.addFolder(drive.rootId, 'a');
	api.addFolder(drive.rootId, 'b');
	api.addFile(drive.rootId, 'file.txt');
	const errors = new ErrorPresenterVM(new FakeTimers());
	const tree = new DriveFolderTreeVM(api, errors);
	tree.setRoot(root);
	return { api, drive, root, a, tree, errors };
}

describe('DriveFolderTreeVM', () => {
	it('loads child folders on first expand and collapses again', async () => {
		const { api, tree } = setup();
		const root = tree.root!;

		await tree.toggle(root);
		expect(root.expanded).toBe(true);
		expect(root.children?.map((n) => n.folder.name)).toEqual(['a', 'b']);

		await tree.toggle(root);
		expect(root.expanded).toBe(false);
		await tree.toggle(root);
		expect(api.calls.filter((c) => c.startsWith('listChildren'))).toHaveLength(1);
	});

	it('pages through folders and stops at the first file', async () => {
		const { api, drive } = setup();
		api.pageSize = 1;
		const folders = await loadChildFolders(api, drive.rootId);
		expect(folders.map((f) => f.name)).toEqual(['a', 'b']);
		expect(api.calls.filter((c) => c.startsWith('listChildren'))).toHaveLength(3);
	});

	it('keeps an expanded subtree when a reload shows its folder renamed', async () => {
		const { api, a, tree } = setup();
		api.addFolder(a.id, 'inner');
		await tree.expand(tree.root!);
		const aNode = tree.root!.children![0]!;
		await tree.expand(aNode);
		await api.updateFile(a.id, { name: 'a2' });

		await tree.invalidate(tree.root!.folder.id);

		expect(tree.root!.children![0]).toBe(aNode);
		expect(aNode.folder.name).toBe('a2');
		expect(aNode.expanded).toBe(true);
	});

	it('shows a failed load and leaves the node collapsed', async () => {
		const { api, tree, errors } = setup();
		api.failNext.set('listChildren', new ApiError({ status: 500, title: 'Boom' }));

		await tree.expand(tree.root!);

		expect(tree.root!.expanded).toBe(false);
		expect(errors.error?.title).toBe('Boom');
	});

	it('selects a folder for the move picker and resets on another drive', async () => {
		const { api, tree } = setup();
		await tree.expand(tree.root!);
		tree.select(tree.root!.children![1]!);
		expect(tree.selectedId).toBe(tree.root!.children![1]!.folder.id);

		const other = api.addDrive('E');
		tree.setRoot(api.files.get(other.rootId)!);
		expect(tree.selectedId).toBeNull();
	});
});

describe('DriveListVM', () => {
	it('lists drives page by page', async () => {
		const api = new FakeDriveApi();
		api.addDrive('Mine');
		api.addDrive('Team', 'write', 'shared');
		api.pageSize = 1;
		const vm = new DriveListVM(api, new FakeTimers());

		await vm.open();
		expect(vm.loaded).toBe(true);
		expect(vm.drives.map((d) => d.name)).toEqual(['Mine']);
		await vm.loadMore();
		expect(vm.drives.map((d) => d.name)).toEqual(['Mine', 'Team']);
		expect(vm.nextPageToken).toBeUndefined();
	});
});

describe('DriveSelection', () => {
	it('toggles items and all items, and keeps only listed ones', () => {
		const selection = new DriveSelection();
		selection.toggle('a');
		selection.toggle('b');
		selection.toggle('a');
		expect([...selection.ids]).toEqual(['b']);

		selection.toggleAll(['a', 'b', 'c']);
		expect(selection.size).toBe(3);
		selection.toggleAll(['a', 'b', 'c']);
		expect(selection.size).toBe(0);

		selection.toggleAll(['a', 'b']);
		selection.retain(['b', 'z']);
		expect(selection.pick([{ id: 'z' }, { id: 'b' }])).toEqual([{ id: 'b' }]);
	});
});
