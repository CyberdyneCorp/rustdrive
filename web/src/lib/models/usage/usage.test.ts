import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { ApiError } from '../problem';
import { FakeUsageApi } from './FakeUsageApi';
import { httpUsageApi } from './httpUsageApi';
import { changesUsage, quotaRefusal, refusalFreeBytes, usagePercent } from './types';

function recorder(body: unknown = {}) {
	const calls: Array<[string, string, string | undefined]> = [];
	const api: ApiFetch = async (path, init) => {
		calls.push([init?.method ?? 'GET', path, typeof init?.body === 'string' ? init.body : undefined]);
		return new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } });
	};
	return { api, calls };
}

describe('usage figures', () => {
	it('computes whole percentages and none without a limit', () => {
		expect(usagePercent(30, 100)).toBe(30);
		expect(usagePercent(96.9, 100)).toBe(96);
		expect(usagePercent(5, null)).toBeNull();
		expect(usagePercent(5, 0)).toBe(100);
	});

	it('reads usage again after file, version and quota changes only', () => {
		expect(['file.created', 'version.deleted', 'quota.warning', 'folder.deleted'].every(changesUsage)).toBe(true);
		expect(changesUsage('comment.created')).toBe(false);
	});

	it('reads the figures of a quota_exceeded problem', () => {
		const error = new ApiError({ status: 507, title: 'Storage quota exceeded', code: 'quota_exceeded' }, undefined, {
			scope: 'user',
			limitBytes: 100,
			usedBytes: 120,
			requiredBytes: 10
		});
		const refusal = quotaRefusal(error)!;
		expect(refusal).toEqual({ scope: 'user', limitBytes: 100, usedBytes: 120, requiredBytes: 10 });
		expect(refusalFreeBytes(refusal)).toBe(0);
		const anonymous = quotaRefusal(new ApiError({ status: 507, title: 'Storage quota exceeded', code: 'quota_exceeded' }))!;
		expect(anonymous.scope).toBeNull();
		expect(refusalFreeBytes(anonymous)).toBeNull();
		expect(quotaRefusal(new ApiError({ status: 403, title: 'Forbidden', code: 'forbidden' }))).toBeNull();
	});
});

describe('httpUsageApi', () => {
	it('calls each usage endpoint', async () => {
		const { api, calls } = recorder({ snapshots: [] });
		const usage = httpUsageApi(api);
		await usage.usage();
		await usage.adminUsage();
		await usage.users({ pageSize: 50, pageToken: 'p2' });
		await usage.setCap('alice@example.com', 1024);
		await usage.clearCap('bob');
		await usage.refreshPlan();
		expect(await usage.snapshots('2026-11-15', '2026-12-14')).toEqual([]);

		expect(calls).toEqual([
			['GET', '/v1/usage', undefined],
			['GET', '/v1/admin/usage', undefined],
			['GET', '/v1/admin/usage/users?pageSize=50&pageToken=p2', undefined],
			['PUT', '/v1/admin/usage/users/alice%40example.com/cap', '{"capBytes":1024}'],
			['DELETE', '/v1/admin/usage/users/bob/cap', undefined],
			['POST', '/v1/admin/usage/refresh-plan', undefined],
			['GET', '/v1/admin/usage/snapshots?from=2026-11-15&to=2026-12-14', undefined]
		]);
	});
});

describe('FakeUsageApi', () => {
	it('lets admins cap members and refuses unknown subjects and non-admins', async () => {
		const api = new FakeUsageApi();
		api.userRows.push({ subject: 'u', usedBytes: 1, pendingBytes: 0, capBytes: null, level: 0 });
		expect((await api.setCap('u', 5)).capBytes).toBe(5);
		await expect(api.setCap('nobody', 5)).rejects.toMatchObject({ status: 422 });
		api.isAdmin = false;
		await expect(api.users()).rejects.toBeInstanceOf(ApiError);
		expect((await api.usage()).tenant.plan).toBe('pro');
	});
});
