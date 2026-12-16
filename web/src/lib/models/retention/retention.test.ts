import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { FakeRetentionApi } from './FakeRetentionApi';
import { httpRetentionApi } from './httpRetentionApi';
import { allRules, inheritsAll, sameRules } from './types';

function recorder(body: unknown) {
	const calls: Array<[string, string, unknown]> = [];
	const api: ApiFetch = async (path, init) => {
		calls.push([init?.method ?? 'GET', path, typeof init?.body === 'string' ? JSON.parse(init.body) : undefined]);
		return new Response(JSON.stringify(body), { headers: { 'content-type': 'application/json' } });
	};
	return { api, calls };
}

describe('retention rules', () => {
	it('names every rule, the absent ones as inherited', () => {
		expect(allRules(undefined)).toEqual({ trashDays: null, versionKeepLast: null, versionKeepDays: null });
		expect(allRules({ trashDays: 'forever' })).toEqual({ trashDays: 'forever', versionKeepLast: null, versionKeepDays: null });
		expect(inheritsAll(allRules({}))).toBe(true);
		expect(inheritsAll(allRules({ versionKeepLast: 1 }))).toBe(false);
		expect(sameRules(allRules({ trashDays: 7 }), allRules({ trashDays: 7 }))).toBe(true);
		expect(sameRules(allRules({ trashDays: 7 }), allRules({ versionKeepDays: 7 }))).toBe(false);
	});
});

describe('httpRetentionApi', () => {
	it('calls each policy endpoint, with every rule in a change', async () => {
		const { api, calls } = recorder({ policies: [{ scope: 'tenant' }] });
		const retention = httpRetentionApi(api);
		const rules = allRules({ versionKeepLast: 5 });

		expect(await retention.policies()).toEqual([{ scope: 'tenant' }]);
		await retention.policy('f/1');
		await retention.preview('tenant', rules);
		await retention.setPolicy('f1', rules, 'token');
		await retention.cancelPending('f1');

		const sent = { trashDays: null, versionKeepLast: 5, versionKeepDays: null };
		expect(calls).toEqual([
			['GET', '/v1/admin/retention/policies', undefined],
			['GET', '/v1/admin/retention/policies/f%2F1', undefined],
			['POST', '/v1/admin/retention/policies/preview', { scope: 'tenant', rules: sent }],
			['PUT', '/v1/admin/retention/policies/f1', { rules: sent, confirmationToken: 'token' }],
			['DELETE', '/v1/admin/retention/policies/f1/pending', undefined]
		]);
	});
});

describe('FakeRetentionApi', () => {
	it('lets the nearest scope win, rule by rule', async () => {
		const api = new FakeRetentionApi();
		api.seed('tenant', { trashDays: 60 });
		api.seed('f1', { versionKeepLast: 5 });
		const [tenant, folder] = await api.policies();
		expect(tenant!.effective.trashDays).toEqual({ source: 'tenant', value: 60 });
		expect(folder!.effective).toEqual({
			trashDays: { source: 'tenant', value: 60 },
			versionKeepLast: { source: 'f1', value: 5 },
			versionKeepDays: null
		});
	});

	it('takes the token of a shortening once, for that change only', async () => {
		const api = new FakeRetentionApi();
		const rules = allRules({ trashDays: 7 });
		const refused = { status: 409, problem: { code: 'confirmation_invalid' } };
		await expect(api.setPolicy('tenant', rules, null)).rejects.toMatchObject(refused);
		const { confirmationToken } = await api.preview('tenant', rules);
		await expect(api.setPolicy('tenant', allRules({ trashDays: 6 }), confirmationToken!)).rejects.toMatchObject(refused);
		expect((await api.setPolicy('tenant', rules, confirmationToken!)).pending?.rules).toEqual(rules);
		await expect(api.setPolicy('tenant', rules, confirmationToken!)).rejects.toMatchObject(refused);
	});
});
