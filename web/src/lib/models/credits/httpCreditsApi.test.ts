import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { httpCreditsApi } from './httpCreditsApi';

describe('httpCreditsApi', () => {
	it('reads the balance and a ledger page', async () => {
		const paths: string[] = [];
		const credits = { balance: '42', ledger: [], nextPageToken: null };
		const api: ApiFetch = async (path) => {
			paths.push(path);
			return new Response(JSON.stringify(credits), { status: 200, headers: { 'content-type': 'application/json' } });
		};

		expect(await httpCreditsApi(api).get()).toEqual(credits);
		await httpCreditsApi(api).get('p2');

		expect(paths).toEqual(['/v1/admin/credits', '/v1/admin/credits?pageToken=p2']);
	});
});
