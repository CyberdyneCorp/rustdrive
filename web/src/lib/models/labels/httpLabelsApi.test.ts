import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { httpLabelsApi, LABEL_PAGE_SIZE } from './httpLabelsApi';

interface Sent {
	path: string;
	method: string;
	body?: unknown;
}

const FINANCE = { id: 'l1', name: 'finance', color: '#2e7d32', createdBy: 'ada', createdAt: '2026-01-01T00:00:00Z' };
const LEGAL = { ...FINANCE, id: 'l2', name: 'legal' };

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

describe('httpLabelsApi', () => {
	it('lists the whole catalog, page by page', async () => {
		const { api, sent } = recordingApi({ labels: [FINANCE], nextPageToken: 'p2' }, { labels: [LEGAL], nextPageToken: null });

		expect(await httpLabelsApi(api).listLabels()).toEqual([FINANCE, LEGAL]);
		expect(sent.map((s) => s.path)).toEqual([
			`/v1/labels?pageSize=${LABEL_PAGE_SIZE}`,
			`/v1/labels?pageSize=${LABEL_PAGE_SIZE}&pageToken=p2`
		]);
	});

	it('creates, updates and deletes catalog labels', async () => {
		const { api, sent } = recordingApi(FINANCE, FINANCE, null);
		const labels = httpLabelsApi(api);

		expect(await labels.createLabel({ name: 'finance', color: '#2e7d32' })).toEqual(FINANCE);
		await labels.updateLabel('l/1', { color: '#1565c0' });
		await labels.deleteLabel('l1');

		expect(sent).toEqual([
			{ path: '/v1/labels', method: 'POST', body: { name: 'finance', color: '#2e7d32' } },
			{ path: '/v1/labels/l%2F1', method: 'PATCH', body: { color: '#1565c0' } },
			{ path: '/v1/labels/l1', method: 'DELETE' }
		]);
	});

	it("reads a file's labels through the labels expansion", async () => {
		const { api, sent } = recordingApi({ id: 'f1', labels: [FINANCE] }, { id: 'f2' });
		const labels = httpLabelsApi(api);

		expect(await labels.labelsOf('f1')).toEqual([FINANCE]);
		// A server that does not expand labels yet answers without them: no labels.
		expect(await labels.labelsOf('f2')).toEqual([]);
		expect(sent[0]!.path).toBe('/v1/files/f1?fields=id%2Clabels');
	});

	it('attaches and detaches by label ID', async () => {
		const { api, sent } = recordingApi(null);
		const labels = httpLabelsApi(api);

		await labels.attachLabel('f1', 'l1');
		await labels.detachLabel('f1', 'l1');

		expect(sent).toEqual([
			{ path: '/v1/files/f1/labels/l1', method: 'PUT' },
			{ path: '/v1/files/f1/labels/l1', method: 'DELETE' }
		]);
	});
});
