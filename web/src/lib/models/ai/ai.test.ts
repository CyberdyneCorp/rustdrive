import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { apiErrorFromResponse } from '../problem';
import { insightsOf } from './FakeInsightsApi';
import { httpAiAdminApi } from './httpAiAdminApi';
import { httpInsightsApi } from './httpInsightsApi';
import { isFinalReason } from './types';

/** An API that gives `answers` in order, with the client's rule that a non-2xx answer rejects. */
function answering(...answers: Response[]) {
	const calls: Array<{ call: string; init: RequestInit | undefined }> = [];
	const api: ApiFetch = async (path, init) => {
		calls.push({ call: `${init?.method ?? 'GET'} ${path}`, init });
		const response = answers.shift()!;
		if (!response.ok) throw await apiErrorFromResponse(response);
		return response;
	};
	return { api, calls };
}

const json = (status: number, body: unknown, headers: Record<string, string> = {}) =>
	new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json', ...headers } });
const problem = (status: number, code: string, extra: object = {}, headers: Record<string, string> = {}) =>
	json(status, { status, code, title: 'Problem', ...extra }, headers);

describe('httpInsightsApi', () => {
	it('reads, asks and deletes at the file, outside the HTTP cache', async () => {
		const ready = insightsOf('f');
		const body = ready.kind === 'ready' ? ready.insights : null;
		const { api, calls } = answering(json(200, body), json(200, body), new Response(null, { status: 204 }));
		const insights = httpInsightsApi(api);
		const signal = new AbortController().signal;

		expect(await insights.read('a/b', signal)).toEqual(ready);
		expect(await insights.request('f')).toEqual(ready);
		await insights.remove('f');

		expect(calls.map((c) => c.call)).toEqual(['GET /v1/files/a%2Fb/insights', 'POST /v1/files/f/insights', 'DELETE /v1/files/f/insights']);
		expect(calls[0]!.init).toMatchObject({ signal, cache: 'no-store' });
		expect(calls[1]!.init).toMatchObject({ cache: 'no-store' });
	});

	it('takes the wait of a 202 from Retry-After, or the usual one without it', async () => {
		const { api } = answering(
			json(202, { state: 'making' }, { 'retry-after': '7' }),
			json(202, { state: 'making' }),
			json(202, { state: 'waiting' })
		);
		const insights = httpInsightsApi(api);
		expect(await insights.request('f')).toEqual({ kind: 'pending', state: 'making', retryAfterSeconds: 7 });
		expect(await insights.read('f')).toEqual({ kind: 'pending', state: 'making', retryAfterSeconds: 2 });
		expect(await insights.read('f')).toEqual({ kind: 'pending', state: 'waiting', retryAfterSeconds: 60 });
	});

	it('answers "none", with its reason and wait, and "off"; other failures reject', async () => {
		const { api } = answering(
			problem(404, 'no_insights'),
			problem(404, 'no_insights', { reason: 'timeout' }, { 'retry-after': '3600' }),
			problem(404, 'ai_off'),
			problem(404, 'not_found'),
			problem(429, 'ai_limit')
		);
		const insights = httpInsightsApi(api);
		expect(await insights.read('f')).toEqual({ kind: 'none', reason: null, retryAfterSeconds: 0 });
		expect(await insights.read('f')).toEqual({ kind: 'none', reason: 'timeout', retryAfterSeconds: 3600 });
		expect(await insights.read('f')).toEqual({ kind: 'off' });
		await expect(insights.read('f')).rejects.toMatchObject({ status: 404 });
		await expect(insights.request('f')).rejects.toMatchObject({ status: 429 });
	});

	it('knows which reasons are final', () => {
		expect(['unsupported', 'damaged', 'too_large', 'no_text', 'memory', 'crashed'].every(isFinalReason)).toBe(true);
		expect(['timeout', 'bad_answer', 'error', 'something_new', null].some(isFinalReason)).toBe(false);
	});
});

describe('httpAiAdminApi', () => {
	it('sends back the provider and the notice hash it was given, and withdraws', async () => {
		const { api, calls } = answering(json(200, {}), json(200, {}), json(200, {}));
		const admin = httpAiAdminApi(api);
		await admin.status();
		await admin.consent({ id: 'example', noticeSha256: 'ab' });
		await admin.withdraw();
		expect(calls.map((c) => c.call)).toEqual(['GET /v1/admin/ai', 'PUT /v1/admin/ai', 'PUT /v1/admin/ai']);
		expect(calls.slice(1).map((c) => JSON.parse(c.init!.body as string))).toEqual([
			{ enabled: true, providerId: 'example', noticeSha256: 'ab' },
			{ enabled: false }
		]);
	});

	it('answers null while the operator has the feature off, and rejects otherwise', async () => {
		const { api } = answering(problem(404, 'ai_off'), problem(409, 'conflict'));
		const admin = httpAiAdminApi(api);
		expect(await admin.status()).toBeNull();
		await expect(admin.consent({ id: 'example', noticeSha256: 'ab' })).rejects.toMatchObject({ status: 409 });
	});
});
