import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { httpLegalHoldsApi } from './httpLegalHoldsApi';

describe('httpLegalHoldsApi', () => {
	it('calls each legal-hold endpoint', async () => {
		const calls: Array<[string, string, unknown]> = [];
		const body = { holds: [], targets: [], nextPageToken: 'p2' };
		const api: ApiFetch = async (path, init) => {
			calls.push([init?.method ?? 'GET', path, typeof init?.body === 'string' ? JSON.parse(init.body) : undefined]);
			return new Response(JSON.stringify(body), { headers: { 'content-type': 'application/json' } });
		};
		const holds = httpLegalHoldsApi(api);
		const targets = [{ nodeId: 'n1' }, { user: 'bob' }];

		expect(await holds.holds('all')).toEqual({ items: [], nextPageToken: 'p2' });
		await holds.holds('active', 'p2');
		expect(await holds.targets('h/1', 'p2')).toEqual({ items: [], nextPageToken: 'p2' });
		await holds.place({ name: 'Case 7', reason: 'litigation', targets });
		await holds.addTargets('h1', targets);
		await holds.release('h1', 'settled', 'Case 7');

		expect(calls).toEqual([
			['GET', '/v1/admin/legal-holds?state=all', undefined],
			['GET', '/v1/admin/legal-holds?state=active&pageToken=p2', undefined],
			['GET', '/v1/admin/legal-holds/h%2F1/targets?pageToken=p2', undefined],
			['POST', '/v1/admin/legal-holds', { name: 'Case 7', reason: 'litigation', targets }],
			['POST', '/v1/admin/legal-holds/h1/targets', { targets }],
			['POST', '/v1/admin/legal-holds/h1/release', { reason: 'settled', confirmName: 'Case 7' }]
		]);
	});
});
