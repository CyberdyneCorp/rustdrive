import { describe, expect, it, vi } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import type { DriveFile } from '$lib/models/drive/types';
import { FakeVersionsApi } from '$lib/models/versions/FakeVersionsApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { DriveBrowserVM } from '../drive/DriveBrowserVM.svelte';
import { RETAINED_TITLE } from '../presentError';
import { VersionHistoryVM } from './VersionHistoryVM.svelte';

async function setup() {
	const files = new FakeDriveApi();
	const drive = files.addDrive('My Drive');
	const file = files.addFile(drive.rootId, 'plan.txt');
	const versions = new FakeVersionsApi(files.files);
	versions.addVersion(file.id, 100);
	versions.addVersion(file.id, 250);
	const downloads: string[] = [];
	const changed: DriveFile[] = [];
	const browser = new DriveBrowserVM(files, new FakeTimers());
	await browser.open(drive.id);
	const vm = new VersionHistoryVM({
		versions,
		files,
		downloader: { download: async (fileId, name, versionId) => void downloads.push(`${fileId}:${name}:${versionId}`) },
		onFileChanged: (f) => {
			changed.push(f);
			void browser.refresh();
		},
		timers: new FakeTimers()
	});
	await vm.open(file.id);
	return { files, versions, file, vm, browser, downloads, changed };
}

const numbers = (vm: VersionHistoryVM) => vm.versions.map((v) => [v.number, v.current]);

describe('VersionHistoryVM', () => {
	it('lists versions newest first', async () => {
		const { vm } = await setup();
		expect(vm.file?.name).toBe('plan.txt');
		expect(numbers(vm)).toEqual([
			[2, true],
			[1, false]
		]);
	});

	it('restores an older version as a new current one and the list view shows its size', async () => {
		const { vm, browser, changed } = await setup();
		expect(browser.items[0]?.size).toBe(250);

		await vm.restore(vm.versions[1]!);

		expect(numbers(vm)).toEqual([
			[3, true],
			[2, false],
			[1, false]
		]);
		expect(vm.versions[0]?.size).toBe(100);
		expect(changed.map((f) => f.size)).toEqual([100]);
		await vi.waitFor(() => expect(browser.items[0]?.size).toBe(100));
	});

	it('labels a version, clears the label and sets keep-forever', async () => {
		const { vm } = await setup();

		await vm.setLabel(vm.versions[1]!, ' Draft ');
		expect(vm.versions[1]?.label).toBe('Draft');
		await vm.setLabel(vm.versions[1]!, '');
		expect(vm.versions[1]?.label).toBeNull();
		await vm.setKeepForever(vm.versions[1]!, true);
		expect(vm.versions[1]?.keepForever).toBe(true);
	});

	it('downloads a specific version under the file name', async () => {
		const { vm, file, downloads } = await setup();
		await vm.download(vm.versions[1]!);
		expect(downloads).toEqual([`${file.id}:plan.txt:${vm.versions[1]!.id}`]);
	});

	it('deletes an old version and shows why the current one cannot be deleted', async () => {
		const { vm } = await setup();

		await vm.remove(vm.versions[1]!);
		expect(numbers(vm)).toEqual([[2, true]]);

		await vm.remove(vm.versions[0]!);
		expect(numbers(vm)).toEqual([[2, true]]);
		expect(vm.errors.error).toMatchObject({ status: 409, title: 'The current version cannot be deleted.' });
	});

	it('says the retention rules keep a version it could not delete, without naming a hold', async () => {
		const { vm, versions } = await setup();
		versions.retained.add(vm.versions[1]!.id);

		await vm.remove(vm.versions[1]!);

		expect(vm.versions).toHaveLength(2);
		expect(vm.errors.error).toMatchObject({ status: 409, code: 'retained', title: RETAINED_TITLE, retryable: false });
		expect(JSON.stringify(vm.errors.error)).not.toMatch(/hold|legal/i);
	});

	it('pages through a long history', async () => {
		const { vm, versions, file } = await setup();
		versions.pageSize = 1;
		await vm.open(file.id);
		expect(vm.versions).toHaveLength(1);
		await vm.loadMore();
		expect(numbers(vm)).toEqual([
			[2, true],
			[1, false]
		]);
	});

	it('shows not found for a file the user cannot access', async () => {
		const { vm } = await setup();
		await vm.open('gone');
		expect(vm.notFound).toBe(true);
		expect(vm.versions).toEqual([]);
	});

	it('reloads when the feed reports a change to this file', async () => {
		const { vm, versions, file } = await setup();
		versions.addVersion(file.id, 1);

		vm.onChanges({ changes: [{ kind: 'version.created', at: 'x', fields: {}, fileId: 'other' }], resync: false });
		await Promise.resolve();
		expect(vm.versions).toHaveLength(2);

		vm.onChanges({ changes: [{ kind: 'version.created', at: 'x', fields: {}, fileId: file.id }], resync: false });
		await vi.waitFor(() => expect(vm.versions).toHaveLength(3));
	});
});
