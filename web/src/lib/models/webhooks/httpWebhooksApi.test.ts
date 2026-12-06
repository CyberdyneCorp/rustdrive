import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { createApiFetch } from '../http/apiFetch';
import { DELIVERY_PAGE_SIZE, httpWebhooksApi, WEBHOOK_PAGE_SIZE } from './httpWebhooksApi';

interface Sent {
	path: string;
	method: string;
	body?: unknown;
}

const HOOK = {
	id: 'w1',
	owner: 'ada',
	targetUrl: 'https://hooks.example.com/rd',
	filter: {},
	status: 'active',
	createdAt: '2026-12-06T10:00:00Z',
	updatedAt: '2026-12-06T10:00:00Z'
};
const DELIVERY = { webhookId: 'msg_1', kind: 'file.created', attempt: 1, status: 'succeeded', at: '2026-12-06T10:00:00Z' };

/** An ApiFetch that records requests and answers them in order with `bodies` (the last repeats). */
function recordingApi(...bodies: unknown[]) {
	const sent: Sent[] = [];
	const api: ApiFetch = async (path, init) => {
		sent.push({
			path,
			method: init?.method ?? 'GET',
			body: typeof init?.body === 'string' ? JSON.parse(init.body) : undefined
		});
		const body = bodies[Math.min(sent.length - 1, bodies.length - 1)] ?? null;
		return new Response(body === null ? null : JSON.stringify(body), {
			status: body === null ? 204 : 200,
			headers: { 'content-type': 'application/json' }
		});
	};
	return { api, sent };
}

describe('httpWebhooksApi', () => {
	it('lists every subscription, page by page', async () => {
		const second = { ...HOOK, id: 'w2' };
		const { api, sent } = recordingApi({ webhooks: [HOOK], nextPageToken: 'p2' }, { webhooks: [second], nextPageToken: null });

		expect(await httpWebhooksApi(api).list()).toEqual([HOOK, second]);
		expect(sent.map((s) => s.path)).toEqual([
			`/v1/webhooks?pageSize=${WEBHOOK_PAGE_SIZE}`,
			`/v1/webhooks?pageSize=${WEBHOOK_PAGE_SIZE}&pageToken=p2`
		]);
	});

	it('creates, reads, updates and deletes a subscription', async () => {
		const created = { ...HOOK, secret: 'whsec_x' };
		const { api, sent } = recordingApi(created, HOOK, HOOK, null);
		const webhooks = httpWebhooksApi(api);

		expect(await webhooks.create({ targetUrl: HOOK.targetUrl, filter: { kinds: ['file.created'] } })).toEqual(created);
		expect(await webhooks.get('w/1')).toEqual(HOOK);
		await webhooks.update('w1', { active: false });
		await webhooks.remove('w1');

		expect(sent).toEqual([
			{ path: '/v1/webhooks', method: 'POST', body: { targetUrl: HOOK.targetUrl, filter: { kinds: ['file.created'] } } },
			{ path: '/v1/webhooks/w%2F1', method: 'GET' },
			{ path: '/v1/webhooks/w1', method: 'PATCH', body: { active: false } },
			{ path: '/v1/webhooks/w1', method: 'DELETE' }
		]);
	});

	it('reads one page of the delivery log at a time', async () => {
		const { api, sent } = recordingApi({ deliveries: [DELIVERY], nextPageToken: 'n2' }, { deliveries: [], nextPageToken: null });
		const webhooks = httpWebhooksApi(api);

		expect(await webhooks.deliveries('w1')).toEqual({ deliveries: [DELIVERY], nextPageToken: 'n2' });
		expect(await webhooks.deliveries('w1', 'n2')).toEqual({ deliveries: [], nextPageToken: undefined });
		expect(sent.map((s) => s.path)).toEqual([
			`/v1/webhooks/w1/deliveries?pageSize=${DELIVERY_PAGE_SIZE}`,
			`/v1/webhooks/w1/deliveries?pageSize=${DELIVERY_PAGE_SIZE}&pageToken=n2`
		]);
	});

	it('replays from a cursor in the query', async () => {
		const { api, sent } = recordingApi(null);
		await httpWebhooksApi(api).replay('w1', 'c+1/2');
		expect(sent).toEqual([{ path: '/v1/webhooks/w1/replay?from=c%2B1%2F2', method: 'POST' }]);
	});

	it('rejects with the problem the server answers, e.g. 410 for an expired cursor', async () => {
		const problem = { type: 'about:blank', title: 'The cursor expired.', status: 410, code: 'cursor_expired' };
		const api = createApiFetch({
			baseUrl: 'https://api.example',
			tokens: { accessToken: async () => 't' },
			fetch: async () => new Response(JSON.stringify(problem), { status: 410, headers: { 'content-type': 'application/problem+json' } })
		});
		await expect(httpWebhooksApi(api).replay('w1', 'old')).rejects.toMatchObject({ status: 410, problem: { code: 'cursor_expired' } });
	});
});
