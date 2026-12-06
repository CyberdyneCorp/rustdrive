import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { ApiError } from '../problem';
import { FakeCreditsApi } from './FakeCreditsApi';
import { httpCreditsApi } from './httpCreditsApi';
import { formatAr } from './types';

describe('formatAr', () => {
	it('converts winston exactly', () => {
		expect(formatAr('0')).toBe('0');
		expect(formatAr('1500000000000')).toBe('1.5');
		expect(formatAr('1')).toBe('0.000000000001');
		expect(formatAr('123456789012345678901')).toBe('123456789.012345678901');
	});
});

describe('FakeCreditsApi', () => {
	it('shows admins the balance and ledger and refuses everyone else', async () => {
		const api = new FakeCreditsApi();
		api.balance = '42';
		api.ledger.push({ kind: 'grant', amount: '42', at: '2026-12-06T10:00:00Z', actor: 'operator' });
		expect(await api.get()).toMatchObject({ balance: '42', ledger: [{ kind: 'grant' }] });
		api.isAdmin = false;
		await expect(api.get()).rejects.toBeInstanceOf(ApiError);
	});
});

describe('httpCreditsApi', () => {
	it('is a contract stub answering 501 until the HTTP call lands', async () => {
		const unused: ApiFetch = async () => new Response();
		await expect(httpCreditsApi(unused).get()).rejects.toMatchObject({ problem: { code: 'not_implemented' } });
	});
});
