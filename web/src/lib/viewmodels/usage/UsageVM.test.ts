import { describe, expect, it, vi } from 'vitest';
import { FakeUsageApi } from '$lib/models/usage/FakeUsageApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { FakeChangeSource } from '../storage/storageTesting';
import { USAGE_REFRESH_MS, UsageVM } from './UsageVM.svelte';

const GIB = 1024 ** 3;

function setup() {
	const api = new FakeUsageApi();
	const timers = new FakeTimers();
	const feed = new FakeChangeSource();
	const vm = new UsageVM({ api, changes: feed, timers });
	return { api, timers, feed, vm };
}

/** Sets the tenant's used bytes (of 100 GB) and its level. */
function tenantAt(api: FakeUsageApi, percent: number, level: number) {
	api.current.tenant = { ...api.current.tenant, usedBytes: percent * GIB, level };
}

describe('UsageVM', () => {
	it('shows the tenant figure against its limit, and the caller first when capped', async () => {
		const { api, vm } = setup();
		await vm.refresh();
		expect(vm.figures).toEqual([{ scope: 'tenant', usedBytes: 30 * GIB, limitBytes: 100 * GIB, percent: 30, band: 0 }]);

		api.current.caller = { usedBytes: 4 * GIB, pendingBytes: 0, capBytes: 10 * GIB, level: 0 };
		await vm.refresh();
		expect(vm.figures.map((f) => [f.scope, f.percent])).toEqual([
			['user', 40],
			['tenant', 30]
		]);
		expect(vm.warning).toBeNull();
	});

	it('shows only the used size of an unlimited tenant, and no warning', async () => {
		const { api, vm } = setup();
		api.current.tenant = { usedBytes: 5 * GIB, pendingBytes: 0, limitBytes: null, level: 0, plan: null };
		await vm.refresh();
		expect(vm.figures).toEqual([{ scope: 'tenant', usedBytes: 5 * GIB, limitBytes: null, percent: null, band: 0 }]);
		expect(vm.banner).toBeNull();
	});

	it('draws a tenant at 96 % in the 95 band and warns with the free space', async () => {
		const { api, vm } = setup();
		tenantAt(api, 96, 95);
		await vm.refresh();
		expect(vm.figures[0]!.band).toBe(95);
		expect(vm.banner).toEqual({ scope: 'tenant', band: 95, freeBytes: 4 * GIB, permanent: false });
	});

	it('hides a dismissed warning until the level rises to 95', async () => {
		const { api, vm } = setup();
		api.current.caller = { usedBytes: 8.5 * GIB, pendingBytes: 0, capBytes: 10 * GIB, level: 80 };
		await vm.refresh();
		expect(vm.banner?.scope).toBe('user');

		vm.dismiss();
		expect(vm.banner).toBeNull();
		api.current.caller.usedBytes = 8.9 * GIB;
		await vm.refresh();
		expect(vm.banner).toBeNull();

		api.current.caller = { ...api.current.caller, usedBytes: 9.6 * GIB, level: 95 };
		await vm.refresh();
		expect(vm.banner).toMatchObject({ scope: 'user', band: 95, permanent: false });
	});

	it('keeps the banner at 100 % whatever the user does', async () => {
		const { api, vm } = setup();
		tenantAt(api, 80, 80);
		await vm.refresh();
		vm.dismiss();
		tenantAt(api, 100, 100);
		await vm.refresh();

		vm.dismiss();
		expect(vm.banner).toEqual({ scope: 'tenant', band: 100, freeBytes: 0, permanent: true });
	});

	it('reads again every 60 s and after uploads, deletes, quota events and resyncs', async () => {
		const { api, timers, feed, vm } = setup();
		const reads = vi.spyOn(api, 'usage');
		vm.start();
		await vi.waitFor(() => expect(timers.pending.size).toBe(1));
		expect([...timers.pending.values()][0]!.ms).toBe(USAGE_REFRESH_MS);
		expect(reads).toHaveBeenCalledTimes(1);

		timers.flush();
		await vi.waitFor(() => expect(reads).toHaveBeenCalledTimes(2));

		feed.change('comment.created', 'f');
		expect(reads).toHaveBeenCalledTimes(2);
		for (const kind of ['file.created', 'file.deleted', 'quota.warning']) {
			feed.change(kind, 'f');
			await vi.waitFor(() => expect(vm.usage).not.toBeNull());
		}
		await vi.waitFor(() => expect(reads.mock.calls.length).toBeGreaterThanOrEqual(3));
		feed.emit({ changes: [], resync: true });
		await vi.waitFor(() => expect(reads.mock.calls.length).toBeGreaterThanOrEqual(4));

		vm.stop();
		expect(feed.subscribers).toBe(0);
		expect(timers.pending.size).toBe(0);
	});

	it('keeps the last figures when a read fails', async () => {
		const { api, vm } = setup();
		await vm.refresh();
		api.failNext = new TypeError('offline');
		await vm.refresh();
		expect(vm.figures[0]!.usedBytes).toBe(30 * GIB);
	});
});
