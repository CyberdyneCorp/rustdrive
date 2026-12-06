import { describe, expect, it } from 'vitest';
import { ApiError } from '../problem';
import { FakeStorageApi } from './FakeStorageApi';
import { httpStorageApi } from './httpStorageApi';

async function code(promise: Promise<unknown>): Promise<string | undefined> {
	try {
		await promise;
		return undefined;
	} catch (error) {
		return error instanceof ApiError ? error.problem.code : String(error);
	}
}

describe('FakeStorageApi', () => {
	it('answers 404 for unreadable files and 403 without write access or the permission', async () => {
		const api = new FakeStorageApi();
		api.addFile('mine');
		api.addFile('theirs', 'read');
		expect(await code(api.storage('nobody'))).toBe('not_found');
		expect(await code(api.pin('theirs'))).toBe('forbidden');
		api.canPin = false;
		expect(await code(api.pin('mine'))).toBe('forbidden');
		api.canArchive = false;
		expect(await code(api.estimate('mine', 'full'))).toBe('forbidden');
	});

	it('pins and shows the pin in the storage state', async () => {
		const api = new FakeStorageApi();
		api.addFile('f');
		await api.pin('f');
		const state = await api.storage('f');
		expect(state.ipfs.map((p) => p.state)).toEqual(['pinning']);
		expect((await api.unpin('f')).state).toBe('unpinning');
	});

	it('archives only with the token of the same estimate, once, and within the balance', async () => {
		const api = new FakeStorageApi();
		api.addFile('f', 'write', 500);
		const estimate = await api.estimate('f', 'full');
		expect(estimate).toMatchObject({ cost: '500', permanent: true, size: 500 });
		expect(await code(api.archive('f', 'anchor', estimate.confirmationToken))).toBe('confirmation_invalid');
		expect((await api.archive('f', 'full', estimate.confirmationToken)).state).toBe('pending');
		expect(await code(api.archive('f', 'full', estimate.confirmationToken))).toBe('confirmation_invalid');
		api.balance = 10n;
		const again = await api.estimate('f', 'full');
		expect(await code(api.archive('f', 'full', again.confirmationToken))).toBe('insufficient_credits');
		expect((await api.storage('f')).arweave).toHaveLength(1);
	});
});

describe('httpStorageApi', () => {
	it('is a contract stub answering 501 until the HTTP calls land', async () => {
		const api = httpStorageApi(async () => new Response());
		for (const call of [() => api.storage('f'), () => api.pin('f'), () => api.estimate('f', 'anchor')]) {
			expect(await code(call())).toBe('not_implemented');
		}
	});
});
