import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import type { Downloader } from '$lib/models/drive/download';
import { ApiError } from '$lib/models/problem';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { DriveBrowserVM } from './DriveBrowserVM.svelte';
import { DriveOperationsVM } from './DriveOperationsVM.svelte';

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

		expect(await ops.moveSelected(target.id)).toBe(true);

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

		expect(await ops.copySelected(target.id)).toBe(false);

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
		expect(await ops.moveSelected(target.id)).toBe(false);
		expect(api.calls).toHaveLength(calls);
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
