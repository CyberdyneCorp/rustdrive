import { describe, expect, it, vi } from 'vitest';
import { FakeStorageApi } from '$lib/models/storage/FakeStorageApi';
import { ARWEAVE_UPLOAD, PIN_IPFS } from '$lib/models/storage/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { StorageStatusVM } from './StorageStatusVM.svelte';
import { CID, completePin, storageSetup } from './storageTesting';

describe('StorageStatusVM', () => {
	it('shows a completed pin and its CID live when ipfs.pinned names the file', async () => {
		const { api, vm, feed } = storageSetup();
		await vm.open('f');
		const stop = vm.follow(feed);
		await vm.pin();
		expect(vm.currentPin?.state).toBe('pinning');

		completePin(api);
		feed.change('ipfs.pinned', 'f');

		await vi.waitFor(() => expect(vm.currentPin).toMatchObject({ state: 'pinned', cid: CID }));
		stop();
		expect(feed.subscribers).toBe(0);
	});

	it('shows a confirmed archive live when arweave.confirmed names the file', async () => {
		const { api, vm, feed } = storageSetup();
		await vm.open('f');
		vm.follow(feed);
		const estimate = await api.estimate('f', 'full');
		await api.archive('f', 'full', estimate.confirmationToken);
		await vm.reload();
		expect(vm.storage?.arweave[0]?.state).toBe('pending');

		Object.assign(api.states.get('f')!.arweave[0]!, { state: 'confirmed', itemId: 'item-1', bundleTx: 'tx-1' });
		feed.change('arweave.confirmed', 'f');

		await vi.waitFor(() => expect(vm.storage?.arweave[0]).toMatchObject({ state: 'confirmed', itemId: 'item-1' }));
	});

	it('reloads only for storage kinds on its own file, and on a resync', async () => {
		const { api, vm, feed } = storageSetup();
		const reads = vi.spyOn(api, 'storage');
		await vm.open('f');
		vm.follow(feed);

		feed.change('ipfs.pinned', 'other');
		feed.change('file.renamed', 'f');
		expect(reads).toHaveBeenCalledTimes(1);

		feed.change('version.created', 'f');
		feed.emit({ changes: [], resync: true });
		expect(reads).toHaveBeenCalledTimes(3);
	});

	it('offers pin and archive to holders of both permissions, and unpin once pinned', async () => {
		const { api, vm } = storageSetup();
		await vm.open('f');
		expect([vm.showPin, vm.showUnpin, vm.showArchive]).toEqual([true, false, true]);

		await vm.pin();
		expect([vm.showPin, vm.showUnpin]).toEqual([false, true]);
		completePin(api);
		await vm.unpin();
		expect(vm.currentPin?.state).toBe('unpinning');
		expect([vm.showPin, vm.showUnpin]).toEqual([true, false]);
	});

	it.each([
		[[ARWEAVE_UPLOAD], [false, false, true]],
		[[PIN_IPFS], [true, false, false]],
		[[], [false, false, false]]
	])('with permissions %j shows [pin, unpin, archive] = %j', async (permissions, shown) => {
		const { vm } = storageSetup(permissions);
		await vm.open('f');
		expect([vm.showPin, vm.showUnpin, vm.showArchive]).toEqual(shown);
		await vm.pin();
		await vm.openArchive();
		expect(vm.archive !== null).toBe(shown[2]);
	});

	it('sends nothing without the permission even when called directly', async () => {
		const { api, vm } = storageSetup([]);
		const pins = vi.spyOn(api, 'pin');
		const estimates = vi.spyOn(api, 'estimate');
		await vm.open('f');
		await vm.pin();
		await vm.openArchive();
		expect(pins).not.toHaveBeenCalled();
		expect(estimates).not.toHaveBeenCalled();
	});

	it('hides every action when the permissions cannot be loaded', async () => {
		const api = new FakeStorageApi();
		api.addFile('f');
		const vm = new StorageStatusVM({
			storage: api,
			permissions: () => Promise.reject(new Error('offline')),
			clipboard: { writeText: async () => undefined },
			timers: new FakeTimers()
		});
		await vm.open('f');
		expect(vm.storage).not.toBeNull();
		expect([vm.showPin, vm.showUnpin, vm.showArchive]).toEqual([false, false, false]);
	});

	it('hides pin and archive once the key is destroyed', async () => {
		const { api, vm } = storageSetup();
		api.states.get('f')!.rustfs.shredded = true;
		await vm.open('f');
		expect(vm.shredded).toBe(true);
		expect([vm.showPin, vm.showArchive]).toEqual([false, false]);
	});

	it('reports a file the caller cannot read as not found', async () => {
		const { vm } = storageSetup();
		await vm.open('missing');
		expect(vm.notFound).toBe(true);
		expect(vm.errors.error).toBeNull();
	});

	it('shows a 403 from the server and keeps the state', async () => {
		const { api, vm } = storageSetup();
		await vm.open('f');
		api.canPin = false;
		await vm.pin();
		expect(vm.errors.error?.code).toBe('forbidden');
		expect(vm.storage?.ipfs).toEqual([]);
	});

	it('copies a CID', async () => {
		const { vm, copied } = storageSetup();
		await vm.open('f');
		await vm.copy(CID);
		expect(copied).toEqual([CID]);
		expect(vm.copied).toBe(CID);
	});

	it('drops an answer for a file it no longer shows', async () => {
		const { api, vm } = storageSetup();
		api.addFile('g');
		const first = vm.open('f');
		await vm.open('g');
		await first;
		expect(vm.storage?.fileId).toBe('g');
	});

	it('reloads after an archive the dialog confirmed', async () => {
		const { vm } = storageSetup();
		await vm.open('f');
		await vm.openArchive();
		await vm.archive!.confirm();
		await vi.waitFor(() => expect(vm.storage?.arweave.map((a) => a.state)).toEqual(['pending']));
		vm.closeArchive();
		expect(vm.archive).toBeNull();
	});
});
