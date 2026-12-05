import { describe, expect, it, vi } from 'vitest';
import { ChangeFeed } from '$lib/models/changes/ChangeFeed';
import type { Change } from '$lib/models/changes/ChangesApi';
import { FakeChangesApi } from '$lib/models/changes/FakeChangesApi';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeSharingApi } from '$lib/models/sharing/FakeSharingApi';
import type { SharedWithMePage } from '$lib/models/sharing/SharingApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { SharedWithMeVM } from './SharedWithMeVM.svelte';

const event = (kind: string, fileId?: string): Change => ({ kind, at: '2026-12-04T10:00:00Z', fields: {}, fileId });

async function settle(): Promise<void> {
	await new Promise((resolve) => setTimeout(resolve, 0));
}

function setup() {
	const files = new FakeDriveApi();
	const drive = files.addDrive("Grace's drive");
	const sharing = new FakeSharingApi();
	const downloads: string[] = [];
	const vm = new SharedWithMeVM({
		sharing,
		downloader: { download: async (fileId, name) => void downloads.push(`${fileId}:${name}`) },
		timers: new FakeTimers()
	});
	return { files, drive, sharing, downloads, vm };
}

const names = (vm: SharedWithMeVM) => vm.items.map((item) => item.file.name);

describe('SharedWithMeVM', () => {
	it('lists shares newest first with sharer, role and date', async () => {
		const { vm, sharing, files, drive } = setup();
		sharing.share(files.addFile(drive.rootId, 'old.txt'), 'viewer', 'grace');
		sharing.share(files.addFolder(drive.rootId, 'Team'), 'editor', 'linus');

		await vm.open();

		expect(names(vm)).toEqual(['Team', 'old.txt']);
		expect(vm.items[0]).toMatchObject({ role: 'editor', sharedBy: 'linus' });
		expect(vm.loaded).toBe(true);
	});

	it('shows a share live when the change feed reports permission.added', async () => {
		const { vm, sharing, files, drive } = setup();
		const changes = new FakeChangesApi();
		const timers = new FakeTimers();
		const feed = new ChangeFeed(changes, timers, 5_000);
		await vm.open();
		const stop = vm.follow(feed);
		await settle();
		expect(vm.items).toEqual([]);

		sharing.share(files.addFile(drive.rootId, 'plan.txt'));
		changes.events.push(event('permission.added', 'new-file'));
		timers.flush();

		await vi.waitFor(() => expect(names(vm)).toEqual(['plan.txt']));
		stop();
		expect(timers.pending.size).toBe(0);
	});

	it('drops a revoked share on permission.removed, and reloads on a change to a listed node', async () => {
		const { vm, sharing, files, drive } = setup();
		const plan = files.addFile(drive.rootId, 'plan.txt');
		sharing.share(plan);
		await vm.open();

		files.files.set(plan.id, { ...plan, name: 'plan v2.txt' });
		sharing.shared[0] = { ...sharing.shared[0]!, file: files.files.get(plan.id)! };
		vm.onChanges({ changes: [event('file.renamed', plan.id)], resync: false });
		await vi.waitFor(() => expect(names(vm)).toEqual(['plan v2.txt']));

		sharing.unshare(plan.id);
		vm.onChanges({ changes: [event('permission.removed', plan.id)], resync: false });
		await vi.waitFor(() => expect(vm.items).toEqual([]));
	});

	it('ignores changes to nodes it does not list, and reloads on a resync', async () => {
		const { vm, sharing, files, drive } = setup();
		await vm.open();
		const loads = () => sharing.calls.filter((c) => c.startsWith('listSharedWithMe')).length;

		vm.onChanges({ changes: [event('file.renamed', 'elsewhere')], resync: false });
		await settle();
		expect(loads()).toBe(1);

		sharing.share(files.addFile(drive.rootId, 'a.txt'));
		vm.onChanges({ changes: [], resync: true });
		await vi.waitFor(() => expect(names(vm)).toEqual(['a.txt']));
	});

	it('pages, keeps the truncation flag and downloads a file', async () => {
		const { vm, sharing, files, drive, downloads } = setup();
		const a = files.addFile(drive.rootId, 'a.txt');
		sharing.share(a);
		sharing.share(files.addFile(drive.rootId, 'b.txt'));
		sharing.pageSize = 1;
		sharing.truncated = true;
		await vm.open();

		await vm.loadMore();
		expect(names(vm)).toEqual(['b.txt', 'a.txt']);
		expect(vm.truncated).toBe(true);

		await vm.download(vm.items[1]!);
		expect(downloads).toEqual([`${a.id}:a.txt`]);
	});

	it('applies only the latest reload when responses arrive out of order', async () => {
		const { vm, sharing, files, drive } = setup();
		const plan = files.addFile(drive.rootId, 'plan.txt');
		sharing.share(plan);
		await vm.open();
		const list = sharing.listSharedWithMe.bind(sharing);
		const held: Array<() => void> = [];
		sharing.listSharedWithMe = async (pageToken) => {
			const page = await list(pageToken);
			return new Promise<SharedWithMePage>((resolve) => held.push(() => resolve(page)));
		};

		// The first reload still sees the share; the second runs after it was revoked.
		vm.onChanges({ changes: [event('permission.added', plan.id)], resync: false });
		await vi.waitFor(() => expect(held).toHaveLength(1));
		sharing.unshare(plan.id);
		vm.onChanges({ changes: [event('permission.removed', plan.id)], resync: false });
		await vi.waitFor(() => expect(held).toHaveLength(2));

		held[1]!();
		await vi.waitFor(() => expect(vm.items).toEqual([]));
		held[0]!();
		await settle();
		expect(vm.items).toEqual([]);
	});

	it('reloads as many pages as were shown', async () => {
		const { vm, sharing, files, drive } = setup();
		sharing.share(files.addFile(drive.rootId, 'a.txt'));
		sharing.share(files.addFile(drive.rootId, 'b.txt'));
		sharing.share(files.addFile(drive.rootId, 'c.txt'));
		sharing.pageSize = 1;
		await vm.open();
		await vm.loadMore();
		expect(names(vm)).toEqual(['c.txt', 'b.txt']);

		sharing.share(files.addFile(drive.rootId, 'd.txt'));
		vm.onChanges({ changes: [event('permission.added', 'd')], resync: false });

		await vi.waitFor(() => expect(names(vm)).toEqual(['d.txt', 'c.txt']));
		expect(vm.nextPageToken).toBe('2');
	});
});
