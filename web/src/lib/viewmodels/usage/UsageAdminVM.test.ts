import { describe, expect, it, vi } from 'vitest';
import { FakeUsageApi } from '$lib/models/usage/FakeUsageApi';
import { ADMIN_QUOTAS } from '$lib/models/usage/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { capBytesOf, UsageAdminVM } from './UsageAdminVM.svelte';

const GIB = 1024 ** 3;

function setup(permissions: readonly string[] = [ADMIN_QUOTAS]) {
	const api = new FakeUsageApi();
	api.userRows.push(
		{ subject: 'alice', usedBytes: 4 * GIB, pendingBytes: 0, capBytes: null, level: 0 },
		{ subject: 'bob', usedBytes: 2 * GIB, pendingBytes: GIB, capBytes: 5 * GIB, level: 0 }
	);
	api.daily.push({ day: '2026-12-13', usedBytes: 6 * GIB, peakBytes: 7 * GIB, pendingBytes: 0, versions: 9, plan: 'pro', limitBytes: 100 * GIB, takenAt: '2026-12-14T00:05:00Z' });
	const vm = new UsageAdminVM({ api, permissions: async () => permissions, now: () => Date.parse('2026-12-15T12:00:00Z'), timers: new FakeTimers() });
	return { api, vm };
}

describe('UsageAdminVM', () => {
	it('loads the plan, the last 30 days and the users for a holder of drive.admin.quotas', async () => {
		const { api, vm } = setup();
		const snapshots = vi.spyOn(api, 'snapshots');
		await vm.open();

		expect(vm.authorized).toBe(true);
		expect(vm.overview).toMatchObject({ planStatus: 'operator', tenant: { plan: 'pro' } });
		expect(vm.users.map((u) => u.subject)).toEqual(['alice', 'bob']);
		expect(snapshots).toHaveBeenCalledWith('2026-11-15', '2026-12-14');
		expect(vm.chartMax).toBe(100 * GIB);
	});

	it('requests no admin endpoint without the permission', async () => {
		const { api, vm } = setup(['drive.webhooks.manage']);
		const calls = (['adminUsage', 'users', 'snapshots'] as const).map((name) => vi.spyOn(api, name));
		await vm.open();
		expect(vm.authorized).toBe(false);
		for (const call of calls) expect(call).not.toHaveBeenCalled();
	});

	it('sets a cap in GB and shows the server answer in the table', async () => {
		const { api, vm } = setup();
		await vm.open();
		vm.editCap(vm.users[0]!);
		vm.draft!.gigabytes = '20';

		expect(await vm.saveCap()).toBe(true);
		expect(vm.users[0]!.capBytes).toBe(20 * GIB);
		expect(vm.draft).toBeNull();
		expect((await api.users()).users[0]!.capBytes).toBe(20 * GIB);
	});

	it('refuses a cap that is not a positive size, and keeps the draft', async () => {
		const { vm } = setup();
		await vm.open();
		vm.editCap(vm.users[1]!);
		expect(vm.draft?.gigabytes).toBe('5');
		vm.draft!.gigabytes = '-1';
		expect(await vm.saveCap()).toBe(false);
		expect(vm.draft?.error).toMatch(/greater than 0/);
		expect(capBytesOf('1.5')).toBe(1.5 * GIB);
		expect(capBytesOf('')).toBeNull();
	});

	it('clears a cap', async () => {
		const { vm } = setup();
		await vm.open();
		expect(await vm.clearCap(vm.users[1]!)).toBe(true);
		expect(vm.users[1]!.capBytes).toBeNull();
	});

	it('shows a failed cap change and keeps the table', async () => {
		const { api, vm } = setup();
		await vm.open();
		vm.editCap(vm.users[0]!);
		vm.draft!.gigabytes = '1';
		api.failNext = new TypeError('offline');
		expect(await vm.saveCap()).toBe(false);
		expect(vm.errors.error?.retryable).toBe(true);
		expect(vm.users[0]!.capBytes).toBeNull();
	});

	it('queues a plan refresh and pages through users', async () => {
		const { api, vm } = setup();
		for (let i = 0; i < 60; i += 1) api.userRows.push({ subject: `u${i}`, usedBytes: 0, pendingBytes: 0, capBytes: null, level: 0 });
		await vm.open();
		expect(vm.users).toHaveLength(50);
		await vm.loadMore();
		expect(vm.users).toHaveLength(62);
		expect(vm.nextPageToken).toBeUndefined();

		await vm.refreshPlan();
		expect(api.refreshes).toBe(1);
		expect(vm.refreshQueued).toBe(true);
	});
});
