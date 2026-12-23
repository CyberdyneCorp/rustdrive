import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import type { Drive } from '$lib/models/drive/types';
import { driveScreen } from '$lib/testing/driveScreen';
import { FakeUploadService } from '$lib/models/upload/FakeUploadService';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { DriveBrowserVM } from './DriveBrowserVM.svelte';
import { ITEMS_TYPE, OPEN_DELAY_MS } from './DriveDragVM';

const ITEMS = [ITEMS_TYPE];
const FILES = ['Files'];

/** Root > Docs > Deep, Reports, a.txt, b.txt, c.txt; the root is open. */
async function setup(access: Drive['access'] = 'write') {
	const api = new FakeDriveApi();
	const drive = api.addDrive('My Drive', access);
	const docs = api.addFolder(drive.rootId, 'Docs');
	const deep = api.addFolder(docs.id, 'Deep');
	const reports = api.addFolder(drive.rootId, 'Reports');
	const [a, b, c] = ['a.txt', 'b.txt', 'c.txt'].map((name) => api.addFile(drive.rootId, name));
	const browser = new DriveBrowserVM(api, new FakeTimers());
	await browser.open(drive.id);
	await browser.tree.expand(browser.tree.root!);
	const timers = new FakeTimers();
	const uploads = new FakeUploadService();
	const { drag, ops } = driveScreen(api, browser, uploads, timers);
	const node = (name: string) => browser.tree.root!.children!.find((child) => child.folder.name === name)!;
	return { api, drive, docs, deep, reports, a: a!, b: b!, c: c!, browser, drag, ops, timers, uploads, node };
}

describe('DriveDragVM', () => {
	it('drags one item, or the whole selection from a selected one', async () => {
		const { drag, browser, a, b, c } = await setup();
		browser.selection.toggle(a.id);
		browser.selection.toggle(b.id);

		expect(drag.start(b).map((item) => item.name)).toEqual(['a.txt', 'b.txt']);
		expect(drag.start(c).map((item) => item.name)).toEqual(['c.txt']);
		expect(browser.selection.size).toBe(2);
	});

	it('takes items on another folder, not on themselves or the folder they are in', async () => {
		const { drag, drive, docs, reports, a, browser } = await setup();
		drag.start(a);
		expect(drag.accepts(reports, ITEMS)).toBe('items');
		expect(drag.accepts({ id: drive.rootId }, ITEMS)).toBeNull();

		drag.start(docs);
		expect(drag.accepts(docs, ITEMS)).toBeNull();
		expect(drag.accepts(reports, ITEMS)).toBe('items');

		// One of several dragged items is as good as the only one.
		browser.selection.toggle(docs.id);
		browser.selection.toggle(a.id);
		drag.start(a);
		expect(drag.accepts(docs, ITEMS)).toBeNull();
	});

	it('refuses a folder below a dragged one once the tree knows it', async () => {
		const { drag, browser, docs, deep, reports, node } = await setup();
		drag.start(docs);
		expect(drag.accepts(deep, ITEMS)).toBe('items');
		await browser.tree.expand(node('Docs'));
		expect(drag.accepts(deep, ITEMS)).toBeNull();
		drag.start(reports);
		expect(drag.accepts(deep, ITEMS)).toBe('items');
	});

	it('takes desktop files on any folder and ignores other drags', async () => {
		const { drag, drive, reports } = await setup();
		expect(drag.accepts(reports, FILES)).toBe('files');
		expect(drag.accepts({ id: drive.rootId }, FILES)).toBe('files');
		for (const types of [[], ['text/plain'], ['text/uri-list', 'text/html']]) expect(drag.accepts(reports, types)).toBeNull();
	});

	it('takes no items that another tab or an earlier drag left', async () => {
		const { drag, reports, a } = await setup();
		expect(drag.accepts(reports, ITEMS)).toBeNull();
		drag.start(a);
		drag.end();
		expect(drag.accepts(reports, ITEMS)).toBeNull();
	});

	it('drags nothing in a drive the user may only read; files are left to the API, as in the picker', async () => {
		const { drag, reports, a } = await setup('read');
		expect(drag.canDrag).toBe(false);
		expect(drag.start(a)).toEqual([]);
		expect(drag.accepts(reports, ITEMS)).toBeNull();
		expect(drag.accepts(reports, FILES)).toBe('files');
	});

	it('takes no items while another operation runs', async () => {
		const { drag, ops, reports, a, b } = await setup();
		const running = ops.toggleStar(b);
		drag.start(a);
		expect(drag.accepts(reports, ITEMS)).toBeNull();
		await running;
		expect(drag.accepts(reports, ITEMS)).toBe('items');
	});

	it('moves dropped items and uploads dropped files into the folder', async () => {
		const { api, drag, ops, reports, a, uploads } = await setup();
		drag.start(a);
		await drag.dropItems(reports);
		expect(api.children(reports.id).map((file) => file.name)).toEqual(['a.txt']);
		expect(ops.moved?.target?.name).toBe('Reports');

		await drag.dropFiles(reports, Promise.resolve([{ file: new File(['x'], 'x.txt'), folders: [] }]));
		expect(uploads.started.map((upload) => [upload.file.name, upload.target.parentId])).toEqual([['x.txt', reports.id]]);
	});

	it('opens a closed tree folder a drag rests on, once', async () => {
		const { drag, timers, node } = await setup();
		drag.hover(node('Docs'), FILES);
		drag.hover(node('Docs'), FILES);
		expect([...timers.pending.values()].map((timer) => timer.ms)).toEqual([OPEN_DELAY_MS]);
		timers.flush();
		await expect.poll(() => node('Docs').expanded).toBe(true);
		drag.leave();
		drag.hover(node('Docs'), FILES);
		expect(timers.pending.size).toBe(0);
	});

	it('opens nothing for a drag that moved on, ended, or is of another kind', async () => {
		const { drag, timers, node } = await setup();
		drag.hover(node('Docs'), ITEMS);
		drag.hover(node('Reports'), ITEMS);
		expect(timers.pending.size).toBe(1);
		drag.leave();
		expect(timers.pending.size).toBe(0);
		drag.hover(node('Docs'), ITEMS);
		drag.end();
		expect(timers.pending.size).toBe(0);
		drag.hover(node('Docs'), ['text/plain']);
		expect(timers.pending.size).toBe(0);
	});
});
