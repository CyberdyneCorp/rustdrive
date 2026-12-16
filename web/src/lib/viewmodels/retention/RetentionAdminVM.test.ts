import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeLegalHoldsApi } from '$lib/models/legalHolds/FakeLegalHoldsApi';
import { ADMIN_LEGAL_HOLD } from '$lib/models/legalHolds/types';
import { ApiError } from '$lib/models/problem';
import { FakeRetentionApi } from '$lib/models/retention/FakeRetentionApi';
import { ADMIN_RETENTION } from '$lib/models/retention/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { RetentionAdminVM } from './RetentionAdminVM.svelte';

function setup(permissions: () => Promise<string[]>) {
	const retention = new FakeRetentionApi();
	const legalHolds = new FakeLegalHoldsApi();
	const files = new FakeDriveApi();
	const vm = new RetentionAdminVM({ retention, legalHolds, files, permissions, timers: new FakeTimers() });
	return { vm, calls: () => ({ retention: retention.calls, legalHolds: legalHolds.calls, files: files.calls }) };
}

describe('RetentionAdminVM', () => {
	it.each([
		['neither permission', ['drive.admin.quotas'], [], []],
		['policies only', [ADMIN_RETENTION], ['policies'], []],
		['holds only', [ADMIN_LEGAL_HOLD], [], ['holds:active']],
		['both', [ADMIN_RETENTION, ADMIN_LEGAL_HOLD], ['policies'], ['holds:active']]
	])('with %s requests only what is allowed', async (_, permissions, retention, legalHolds) => {
		const { vm, calls } = setup(async () => permissions);
		await vm.open();
		expect(calls()).toEqual({ retention, legalHolds, files: [] });
		expect(vm.policies !== null).toBe(retention.length > 0);
		expect(vm.legalHolds !== null).toBe(legalHolds.length > 0);
		expect(vm.authorized).toBe(retention.length + legalHolds.length > 0);
	});

	it('requests nothing while the permissions are not known', async () => {
		const { vm, calls } = setup(async () => {
			throw new ApiError({ status: 503, title: 'Service Unavailable' });
		});
		await vm.open();
		expect(vm.authorized).toBeNull();
		expect(vm.errors.error?.status).toBe(503);
		expect(calls()).toEqual({ retention: [], legalHolds: [], files: [] });
	});
});
