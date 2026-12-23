import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import type { Downloader } from '$lib/models/drive/download';
import { ApiError } from '$lib/models/problem';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { DriveBrowserVM } from './DriveBrowserVM.svelte';
import { DriveOperationsVM } from './DriveOperationsVM.svelte';
import { MoveLog } from './MoveLog.svelte';

async function setup() {
	const api = new FakeDriveApi();
	const drive = api.addDrive('My Drive');
	const source = api.addFolder(drive.rootId, 'Source');
	const target = api.addFolder(drive.rootId, 'Target');
	for (const name of ['a.txt', 'b.txt', 'c.txt', 'd.txt']) api.addFile(source.id, name);
	const downloads: string[] = [];
	const downloader: Downloader = {
		async download(fileId, name) {
			if (name === 'broken.txt') throw new ApiError({ status: 410, title: 'Content destroyed', code: 'content_destroyed' });
			downloads.push(`${fileId}:${name}`);
		}
	};
	const browser = new DriveBrowserVM(api, new FakeTimers());
	await browser.open(drive.id, source.id);
	const ops = new DriveOperationsVM(api, browser, downloader);
	return { api, browser, ops, source, target, downloads };
}

const names = (items: { name: string }[]) => items.map((i) => i.name).sort();
const item = (browser: DriveBrowserVM, name: string) => browser.items.find((i) => i.name === name)!;

describe('DriveOperationsVM', () => {
	it('moves three selected files to another folder', async () => {
		const { api, browser, ops, source, target } = await setup();
		for (const name of ['a.txt', 'b.txt', 'c.txt']) browser.selection.toggle(item(browser, name).id);

		expect(await ops.moveSelected(target)).toBe(true);

		expect(names(api.children(target.id))).toEqual(['a.txt', 'b.txt', 'c.txt']);
		expect(names(api.children(source.id))).toEqual(['d.txt']);
		expect(names(browser.items)).toEqual(['d.txt']);
		expect(browser.selection.size).toBe(0);
		expect(ops.failures).toEqual([]);
	});

	it('copies the selection and reports the items that conflict', async () => {
		const { api, browser, ops, source, target } = await setup();
		api.addFile(target.id, 'b.txt');
		for (const name of ['a.txt', 'b.txt']) browser.selection.toggle(item(browser, name).id);

		expect(await ops.copySelected(target)).toBe(false);

		expect(names(api.children(target.id))).toEqual(['a.txt', 'b.txt']);
		expect(names(api.children(source.id))).toHaveLength(4);
		expect(ops.failures).toEqual([
			{ name: 'b.txt', error: expect.objectContaining({ status: 409, code: 'name_conflict' }) }
		]);
		// The selection stays, so the user can retry the failed item elsewhere.
		expect(browser.selection.size).toBe(2);
	});

	it('trashes the selection', async () => {
		const { api, browser, ops, source } = await setup();
		browser.selection.toggleAll(browser.items.map((i) => i.id));

		await ops.trashSelected();

		expect(api.children(source.id)).toEqual([]);
		expect(api.children(source.id, true)).toHaveLength(4);
		expect(browser.items).toEqual([]);
	});

	it('renames, and keeps the old name on a conflict', async () => {
		const { browser, ops } = await setup();

		expect(await ops.rename(item(browser, 'a.txt'), ' z.txt ')).toBe(true);
		expect(names(browser.items)).toEqual(['b.txt', 'c.txt', 'd.txt', 'z.txt']);

		expect(await ops.rename(item(browser, 'b.txt'), 'c.txt')).toBe(false);
		expect(names(browser.items)).toEqual(['b.txt', 'c.txt', 'd.txt', 'z.txt']);
		expect(ops.failures).toEqual([
			{ name: 'b.txt', error: expect.objectContaining({ code: 'name_conflict', title: 'An item with this name already exists.' }) }
		]);

		ops.dismissFailures();
		expect(ops.failures).toEqual([]);
	});

	it('ignores an empty or unchanged name', async () => {
		const { api, browser, ops } = await setup();
		const calls = api.calls.length;
		expect(await ops.rename(item(browser, 'a.txt'), '  ')).toBe(false);
		expect(await ops.rename(item(browser, 'a.txt'), 'a.txt')).toBe(false);
		expect(await ops.createFolder(' ')).toBe(false);
		expect(api.calls).toHaveLength(calls);
	});

	it('creates a folder in the open folder', async () => {
		const { browser, ops } = await setup();

		expect(await ops.createFolder('New')).toBe(true);
		expect(browser.items[0]).toMatchObject({ name: 'New', kind: 'folder' });

		expect(await ops.createFolder('New')).toBe(false);
		expect(ops.failures[0]?.error.code).toBe('name_conflict');
	});

	it('stars and unstars', async () => {
		const { browser, ops } = await setup();

		await ops.toggleStar(item(browser, 'a.txt'));
		expect(item(browser, 'a.txt').starred).toBe(true);
		await ops.toggleStar(item(browser, 'a.txt'));
		expect(item(browser, 'a.txt').starred).toBe(false);
	});

	it('downloads a file under its name and reports a failed download', async () => {
		const { api, browser, ops, source, downloads } = await setup();
		const a = item(browser, 'a.txt');

		expect(await ops.download(a)).toBe(true);
		expect(downloads).toEqual([`${a.id}:a.txt`]);

		const broken = api.addFile(source.id, 'broken.txt');
		expect(await ops.download(broken)).toBe(false);
		expect(ops.failures[0]).toEqual({ name: 'broken.txt', error: expect.objectContaining({ code: 'content_destroyed' }) });
	});

	it('does nothing without a selection', async () => {
		const { api, ops, target } = await setup();
		const calls = api.calls.length;
		expect(await ops.moveSelected(target)).toBe(false);
		expect(api.calls).toHaveLength(calls);
	});

	it('moves, copies and trashes given items, and the selection stays', async () => {
		const { api, browser, ops, source, target } = await setup();
		for (const name of ['c.txt', 'd.txt']) browser.selection.toggle(item(browser, name).id);

		expect(await ops.copyItems([item(browser, 'a.txt')], target)).toBe(true);
		expect(await ops.moveItems([item(browser, 'b.txt')], target)).toBe(true);
		expect(await ops.trashItems([item(browser, 'a.txt')])).toBe(true);

		expect(names(api.children(target.id))).toEqual(['a.txt', 'b.txt']);
		expect(names(api.children(source.id))).toEqual(['c.txt', 'd.txt']);
		expect(names(browser.selectedItems)).toEqual(['c.txt', 'd.txt']);
	});

	describe('undoing a move', () => {
		it('reports what moved and from where, and moves it back', async () => {
			const { api, browser, ops, source, target } = await setup();
			const files = [item(browser, 'a.txt'), item(browser, 'b.txt')];

			await ops.moveItems(files, target);
			expect(ops.moved).toEqual({ target, items: files.map((file) => ({ file, from: source.id })) });

			expect(await ops.undoMove()).toBe(true);
			expect(names(api.children(source.id))).toEqual(['a.txt', 'b.txt', 'c.txt', 'd.txt']);
			expect(names(browser.items)).toEqual(['a.txt', 'b.txt', 'c.txt', 'd.txt']);
			expect(ops.moved).toBeNull();
			expect(await ops.undoMove()).toBe(false);
		});

		it('leaves the items that did not move alone', async () => {
			const { api, browser, ops, source, target } = await setup();
			const taken = api.addFile(target.id, 'b.txt');

			expect(await ops.moveItems([item(browser, 'a.txt'), item(browser, 'b.txt'), item(browser, 'c.txt')], target)).toBe(false);
			expect(ops.failures.map((failure) => failure.name)).toEqual(['b.txt']);
			expect(ops.moved?.items.map(({ file }) => file.name)).toEqual(['a.txt', 'c.txt']);

			const stayed = item(browser, 'b.txt').id;
			api.calls.length = 0;
			await ops.undoMove();
			expect(api.calls.filter((call) => call.startsWith('updateFile'))).toHaveLength(2);
			expect(api.calls).not.toContain(`updateFile:${stayed}`);
			expect(api.children(target.id)).toEqual([taken]);
			expect(names(api.children(source.id))).toEqual(['a.txt', 'b.txt', 'c.txt', 'd.txt']);
		});

		it('lists an item it cannot move back and moves the others', async () => {
			const { api, browser, ops, source, target } = await setup();
			await ops.moveItems([item(browser, 'a.txt'), item(browser, 'b.txt')], target);
			api.addFile(source.id, 'a.txt');

			expect(await ops.undoMove()).toBe(false);

			expect(ops.failures.map((failure) => [failure.name, failure.error.code])).toEqual([['a.txt', 'name_conflict']]);
			expect(names(api.children(target.id))).toEqual(['a.txt']);
			expect(names(browser.items)).toEqual(['a.txt', 'b.txt', 'c.txt', 'd.txt']);
			expect(ops.moved).toBeNull();
		});

		it('reports nothing when nothing moved', async () => {
			const { api, browser, ops, source, target } = await setup();
			api.addFile(target.id, 'a.txt');
			await ops.moveItems([item(browser, 'a.txt')], target);
			expect(ops.moved).toBeNull();
			await ops.moveItems([item(browser, 'b.txt')], source);
			expect(ops.moved).toBeNull();
		});

		it('is over with the next operation or when dismissed', async () => {
			const { browser, ops, target } = await setup();
			await ops.moveItems([item(browser, 'a.txt')], target);
			await ops.toggleStar(item(browser, 'b.txt'));
			expect(ops.moved).toBeNull();
			await ops.moveItems([item(browser, 'b.txt')], target);
			ops.dismissMoved();
			expect(ops.moved).toBeNull();
		});

		it('still works from another screen with the same log', async () => {
			const { api, browser, source, target } = await setup();
			const log = new MoveLog();
			const downloader: Downloader = { download: async () => undefined };
			await new DriveOperationsVM(api, browser, downloader, log).moveItems([item(browser, 'a.txt')], target);
			const other = new DriveBrowserVM(api, new FakeTimers());
			await other.open(target.driveId, target.id);
			const ops = new DriveOperationsVM(api, other, downloader, log);

			expect(names(other.items)).toEqual(['a.txt']);
			await ops.undoMove();
			expect(other.items).toEqual([]);
			expect(names(api.children(source.id))).toContain('a.txt');
		});

		it('shows a moved folder at its new place in the tree, and back', async () => {
			const { api, browser, ops, source, target } = await setup();
			const sub = api.addFolder(source.id, 'Sub');
			await browser.open(source.driveId, source.id);
			const child = (name: string) => browser.tree.root!.children!.find((node) => node.folder.name === name)!;
			await browser.tree.expand(child('Source'));
			await browser.tree.expand(child('Target'));
			const shown = (name: string) => child(name).children!.map((node) => node.folder.name);

			await ops.moveItems([sub], target);
			expect([shown('Source'), shown('Target')]).toEqual([[], ['Sub']]);
			await ops.undoMove();
			expect([shown('Source'), shown('Target')]).toEqual([['Sub'], []]);
		});
	});

	describe('undoing a move to the trash', () => {
		it('reports what was trashed and restores it', async () => {
			const { api, browser, ops, source } = await setup();
			const files = [item(browser, 'a.txt'), item(browser, 'b.txt')];
			for (const file of files) browser.selection.toggle(file.id);
			const earlier = api.addFile(source.id, 'earlier.txt');
			await api.trashFile(earlier.id);

			expect(await ops.trashSelected()).toBe(true);
			expect(ops.moved).toEqual({ target: null, items: files.map((file) => ({ file, from: source.id })) });

			api.calls.length = 0;
			expect(await ops.undoMove()).toBe(true);
			expect(api.calls.filter((call) => call.startsWith('restoreFile'))).toEqual(files.map((file) => `restoreFile:${file.id}`));
			expect(names(browser.items)).toEqual(['a.txt', 'b.txt', 'c.txt', 'd.txt']);
			expect(names(api.children(source.id, true))).toEqual(['earlier.txt']);
			expect(ops.moved).toBeNull();
		});

		it('lists the item that was refused and restores the other two', async () => {
			const { api, browser, ops, source } = await setup();
			api.failNext.set('trashFile', new ApiError({ status: 403, title: 'Forbidden' }));

			expect(await ops.trashItems(['a.txt', 'b.txt', 'c.txt'].map((name) => item(browser, name)))).toBe(false);
			expect(ops.failures.map((failure) => failure.name)).toEqual(['a.txt']);
			expect(ops.moved?.items.map(({ file }) => file.name)).toEqual(['b.txt', 'c.txt']);

			const refused = item(browser, 'a.txt').id;
			await ops.undoMove();
			expect(api.calls).not.toContain(`restoreFile:${refused}`);
			expect(names(api.children(source.id))).toEqual(['a.txt', 'b.txt', 'c.txt', 'd.txt']);
		});

		it('lists an item it cannot restore and restores the others', async () => {
			const { api, browser, ops, source } = await setup();
			await ops.trashItems([item(browser, 'a.txt'), item(browser, 'b.txt')]);
			api.failNext.set('restoreFile', new ApiError({ status: 404, title: 'Not found.' }));

			expect(await ops.undoMove()).toBe(false);
			expect(ops.failures.map((failure) => failure.name)).toEqual(['a.txt']);
			expect(names(api.children(source.id))).toEqual(['b.txt', 'c.txt', 'd.txt']);
			expect(ops.moved).toBeNull();
		});

		it('reports nothing when nothing was trashed, and one move at a time', async () => {
			const { api, browser, ops, target } = await setup();
			await ops.moveItems([item(browser, 'a.txt')], target);
			api.failNext.set('trashFile', new ApiError({ status: 403, title: 'Forbidden' }));
			await ops.trashItems([item(browser, 'b.txt')]);
			expect(ops.moved).toBeNull();
			await ops.trashItems([item(browser, 'b.txt')]);
			expect(ops.moved?.target).toBeNull();
			await ops.toggleStar(item(browser, 'c.txt'));
			expect(ops.moved).toBeNull();
		});

		it('takes a trashed folder out of the tree, and back from another folder', async () => {
			const { api, browser, ops, source, target } = await setup();
			const sub = api.addFolder(source.id, 'Sub');
			await browser.open(source.driveId, source.id);
			const node = browser.tree.root!.children!.find(({ folder }) => folder.name === 'Source')!;
			await browser.tree.expand(node);
			const shown = () => browser.tree.root!.children!.find(({ folder }) => folder.name === 'Source')!.children!.map(({ folder }) => folder.name);
			expect(shown()).toEqual(['Sub']);

			await ops.trashItems([sub]);
			expect(shown()).toEqual([]);
			await browser.open(target.driveId, target.id);
			await ops.undoMove();
			expect(shown()).toEqual(['Sub']);
		});
	});

	it('uploads into a given folder instead of the open one', async () => {
		const { api, ops, target } = await setup();
		const added: string[] = [];
		const queue = { add: (_files: Iterable<File>, parentId: string) => added.push(parentId) };
		const picked = [
			{ file: new File(['x'], 'x.txt'), folders: [] },
			{ file: new File(['y'], 'y.jpg'), folders: ['photos'] }
		];

		expect(await ops.upload(picked, queue, target)).toBe(true);

		const photos = api.children(target.id)[0]!;
		expect(photos.name).toBe('photos');
		expect(added).toEqual([target.id, photos.id]);
	});

	it('uploads a folder: creates it in the open folder and queues its files there', async () => {
		const { browser, ops, source } = await setup();
		const added: [string[], string][] = [];
		const queue = { add: (files: Iterable<File>, parentId: string) => added.push([[...files].map((f) => f.name), parentId]) };
		const loose = new File(['x'], 'loose.txt');
		const photo = new File(['y'], 'a.jpg');

		expect(await ops.upload(Promise.resolve([{ file: loose, folders: [] }, { file: photo, folders: ['photos'] }]), queue)).toBe(true);

		const photos = item(browser, 'photos');
		expect(photos.kind).toBe('folder');
		expect(added).toEqual([
			[['loose.txt'], source.id],
			[['a.jpg'], photos.id]
		]);
		expect(ops.failures).toEqual([]);
	});

	it('lists a folder that cannot be created and queues nothing', async () => {
		const { api, ops } = await setup();
		const added: string[] = [];
		const queue = { add: (_files: Iterable<File>, parentId: string) => added.push(parentId) };
		api.failNext.set('createFolder', new ApiError({ status: 403, title: 'Forbidden' }));

		expect(await ops.upload([{ file: new File(['y'], 'a.jpg'), folders: ['photos'] }], queue)).toBe(false);

		expect(added).toEqual([]);
		expect(ops.failures.map((f) => [f.name, f.error.title])).toEqual([['photos', 'Forbidden']]);
	});

	it('lists a drop that could not be read', async () => {
		const { ops } = await setup();
		const queue = { add: () => undefined };

		expect(await ops.upload(Promise.reject(new Error('unreadable')), queue)).toBe(false);

		expect(ops.failures).toHaveLength(1);
	});
});
