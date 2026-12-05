import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { anchorFromWire, anchorToWire } from './httpAnchor';
import { httpAnnotationsApi } from './httpAnnotationsApi';
import type { Anchor } from './types';

interface Sent {
	method: string;
	path: string;
	body?: unknown;
}

/** An ApiFetch that records requests and answers each with `body` as JSON (204 when undefined). */
function recordingApi(body?: unknown) {
	const sent: Sent[] = [];
	const api: ApiFetch = async (path, init) => {
		const request: Sent = { method: init?.method ?? 'GET', path };
		if (typeof init?.body === 'string') request.body = JSON.parse(init.body);
		sent.push(request);
		if (body === undefined) return new Response(null, { status: 204 });
		return new Response(JSON.stringify(body), { headers: { 'content-type': 'application/json' } });
	};
	return { api, sent };
}

const WIRE = {
	id: 'a1',
	fileId: 'f1',
	versionId: 'v1',
	onCurrentVersion: false,
	anchor: { type: 'time_range', start_ms: 1000, end_ms: 5000 },
	body: { text: 'Listen here' },
	author: 'ada',
	createdAt: '2026-12-05T10:00:00Z',
	editedAt: null,
	resolution: { resolvedBy: 'grace', resolvedAt: '2026-12-05T11:00:00Z' }
};

describe('anchor wire mapping', () => {
	it.each<Anchor>([
		{ type: 'text_range', start: 3, end: 9 },
		{ type: 'bbox', page: 2, x: 0.1, y: 0.2, w: 0.3, h: 0.4 },
		{ type: 'time_range', startMs: 1000, endMs: 5000 }
	])('round-trips %o', (anchor) => {
		expect(anchorFromWire(anchorToWire(anchor))).toEqual(anchor);
	});

	it('sends a time range in snake case', () => {
		expect(anchorToWire({ type: 'time_range', startMs: 1, endMs: 2 })).toEqual({ type: 'time_range', start_ms: 1, end_ms: 2 });
	});
});

describe('httpAnnotationsApi', () => {
	it('maps the API annotation to the app type', async () => {
		const { api, sent } = recordingApi({ annotations: [WIRE], nextPageToken: 'n' });

		const page = await httpAnnotationsApi(api).listAnnotations('f 1', { versionId: 'v1', resolved: false }, 'p2');

		expect(sent).toEqual([{ method: 'GET', path: '/v1/files/f%201/annotations?versionId=v1&resolved=false&pageToken=p2' }]);

		expect(page).toEqual({
			nextPageToken: 'n',
			items: [
				{
					id: 'a1',
					fileId: 'f1',
					versionId: 'v1',
					onCurrentVersion: false,
					anchor: { type: 'time_range', startMs: 1000, endMs: 5000 },
					body: { text: 'Listen here' },
					authorId: 'ada',
					createdAt: '2026-12-05T10:00:00Z',
					updatedAt: null,
					resolvedAt: '2026-12-05T11:00:00Z',
					resolvedBy: 'grace'
				}
			]
		});
	});

	it('creates, edits and resolves on the file', async () => {
		const { api, sent } = recordingApi(WIRE);
		const annotations = httpAnnotationsApi(api);

		await annotations.createAnnotation('f 1', { type: 'time_range', startMs: 1, endMs: 2 }, { text: 'x' });
		await annotations.updateAnnotation('f 1', 'a/1', { text: 'y' });
		const resolved = await annotations.setResolved('f 1', 'a1', true);

		expect(resolved.resolvedBy).toBe('grace');
		expect(sent).toEqual([
			{
				method: 'POST',
				path: '/v1/files/f%201/annotations',
				body: { anchor: { type: 'time_range', start_ms: 1, end_ms: 2 }, body: { text: 'x' } }
			},
			{ method: 'PATCH', path: '/v1/files/f%201/annotations/a%2F1', body: { body: { text: 'y' } } },
			{ method: 'PATCH', path: '/v1/files/f%201/annotations/a1', body: { resolved: true } }
		]);
	});

	it('deletes', async () => {
		const { api, sent } = recordingApi();
		await httpAnnotationsApi(api).deleteAnnotation('f1', 'a1');
		expect(sent).toEqual([{ method: 'DELETE', path: '/v1/files/f1/annotations/a1' }]);
	});
});
