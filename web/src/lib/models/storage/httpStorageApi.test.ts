import { describe, expect, it } from 'vitest';
import { createApiFetch, type ApiFetch } from '../http/apiFetch';
import { ApiError } from '../problem';
import { httpStorageApi } from './httpStorageApi';

interface Sent {
	path: string;
	method: string;
	body?: unknown;
}

/** An ApiFetch that records requests and answers each with `body`. */
function recordingApi(body: unknown) {
	const sent: Sent[] = [];
	const api: ApiFetch = async (path, init) => {
		sent.push({
			path,
			method: init?.method ?? 'GET',
			body: typeof init?.body === 'string' ? JSON.parse(init.body) : undefined
		});
		return new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } });
	};
	return { api, sent };
}

describe('httpStorageApi', () => {
	it('reads the storage state and pins and unpins the current version', async () => {
		const state = { fileId: 'f', versionId: 'v', rustfs: { present: true, shredded: false }, ipfs: [], arweave: [] };
		const { api, sent } = recordingApi(state);
		const storage = httpStorageApi(api);

		expect(await storage.storage('f/1')).toEqual(state);
		await storage.pin('f');
		await storage.unpin('f');

		expect(sent).toEqual([
			{ path: '/v1/files/f%2F1/storage', method: 'GET' },
			{ path: '/v1/files/f/ipfs/pin', method: 'POST' },
			{ path: '/v1/files/f/ipfs/pin', method: 'DELETE' }
		]);
	});

	it('asks for an estimate without a token and archives with the estimate token', async () => {
		const { api, sent } = recordingApi({});
		const storage = httpStorageApi(api);

		await storage.estimate('f', 'anchor');
		await storage.archive('f', 'full', 'tok');

		expect(sent).toEqual([
			{ path: '/v1/files/f/arweave', method: 'POST', body: { mode: 'anchor' } },
			{ path: '/v1/files/f/arweave', method: 'POST', body: { mode: 'full', confirmationToken: 'tok' } }
		]);
	});

	it('keeps the balance and the required amount of a 402', async () => {
		const problem = { title: 'Not enough credits', status: 402, code: 'insufficient_credits', balance: '5', required: '9' };
		const api = createApiFetch({
			baseUrl: 'https://api.example.com',
			tokens: { accessToken: async () => 't' },
			fetch: async () =>
				new Response(JSON.stringify(problem), { status: 402, headers: { 'content-type': 'application/problem+json' } })
		});

		const error = await httpStorageApi(api)
			.archive('f', 'full', 'tok')
			.catch((e: unknown) => e);

		expect(error).toBeInstanceOf(ApiError);
		expect((error as ApiError).problem.code).toBe('insufficient_credits');
		expect((error as ApiError).body).toMatchObject({ balance: '5', required: '9' });
	});
});
