import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { HOOK_PAGE_SIZE, httpHooksApi, RUN_PAGE_SIZE } from './httpHooksApi';

interface Sent {
	path: string;
	method: string;
	contentType: string | null;
	body: unknown;
}

const COMPONENT = {
	id: 'c1',
	name: 'reject_executables',
	version: 1,
	sha256: '0'.repeat(64),
	witVersion: '0.1.0',
	size: 8,
	state: 'staged',
	createdBy: 'ada',
	createdAt: '2026-12-06T10:00:00Z'
};
const BINDING = {
	id: 'b1',
	componentId: 'c1',
	trigger: 'pre_commit',
	filter: {},
	priority: 0,
	enabled: false,
	failOpen: false,
	createdAt: '2026-12-06T10:00:00Z',
	updatedAt: '2026-12-06T10:00:00Z'
};

/** An ApiFetch that records requests and answers them in order with `bodies` (the last repeats). */
function recordingApi(...bodies: unknown[]) {
	const sent: Sent[] = [];
	const api: ApiFetch = async (path, init) => {
		const body = init?.body;
		sent.push({
			path,
			method: init?.method ?? 'GET',
			contentType: new Headers(init?.headers).get('Content-Type'),
			body: typeof body === 'string' ? JSON.parse(body) : body
		});
		const answer = bodies[Math.min(sent.length - 1, bodies.length - 1)] ?? null;
		return new Response(answer === null ? null : JSON.stringify(answer), {
			status: answer === null ? 204 : 200,
			headers: { 'content-type': 'application/json' }
		});
	};
	return { api, sent };
}

describe('httpHooksApi', () => {
	it('uploads the component bytes as application/wasm under its name', async () => {
		const { api, sent } = recordingApi(COMPONENT);
		const wasm = new Blob([new Uint8Array([0, 0x61, 0x73, 0x6d])]);

		expect(await httpHooksApi(api).upload('reject_executables', wasm)).toEqual(COMPONENT);
		expect(sent).toEqual([{ path: '/v1/hooks?name=reject_executables', method: 'POST', contentType: 'application/wasm', body: wasm }]);
	});

	it('lists every component and binding, page by page', async () => {
		const { api, sent } = recordingApi(
			{ components: [COMPONENT], nextPageToken: 'p2' },
			{ components: [{ ...COMPONENT, id: 'c2', version: 2 }], nextPageToken: null },
			{ bindings: [BINDING] }
		);
		const hooks = httpHooksApi(api);

		expect((await hooks.components()).map((c) => c.id)).toEqual(['c1', 'c2']);
		expect(await hooks.bindings()).toEqual([BINDING]);
		expect(sent.map((s) => s.path)).toEqual([
			`/v1/hooks?pageSize=${HOOK_PAGE_SIZE}`,
			`/v1/hooks?pageSize=${HOOK_PAGE_SIZE}&pageToken=p2`,
			`/v1/hook-bindings?pageSize=${HOOK_PAGE_SIZE}`
		]);
	});

	it('tests a sample with its name and MIME type in the query and its bytes as the body', async () => {
		const result = { preCommit: { outcome: 'accepted', labels: [], annotations: [], logs: [], fuel: 3, durationMs: 2 } };
		const { api, sent } = recordingApi(result, result);
		const hooks = httpHooksApi(api);
		const content = new Blob(['MZ']);

		expect(await hooks.test('c1', { name: 'a b.exe', mimeType: 'application/x-msdownload', content })).toEqual(result);
		await hooks.test('c1', { name: 'plain', mimeType: '', content });

		expect(sent[0]).toEqual({
			path: '/v1/hooks/c1/test?name=a+b.exe&mimeType=application%2Fx-msdownload',
			method: 'POST',
			contentType: 'application/octet-stream',
			body: content
		});
		expect(sent[1]!.path).toBe('/v1/hooks/c1/test?name=plain');
	});

	it('reads a component, its newest runs, and changes bindings', async () => {
		const run = { id: 'r1', trigger: 'test', outcome: 'accepted', fuel: 1, durationMs: 1, at: '2026-12-06T10:00:00Z' };
		const { api, sent } = recordingApi(COMPONENT, { runs: [run], nextPageToken: 'more' }, BINDING, BINDING, null);
		const hooks = httpHooksApi(api);

		expect(await hooks.component('c1')).toEqual(COMPONENT);
		expect(await hooks.runs('c1')).toEqual([run]);
		await hooks.createBinding({ componentId: 'c1', trigger: 'pre_commit' });
		await hooks.updateBinding('b1', { componentId: 'c2' });
		await hooks.removeBinding('b1');

		expect(sent.map(({ path, method, body }) => ({ path, method, body }))).toEqual([
			{ path: '/v1/hooks/c1', method: 'GET', body: undefined },
			{ path: `/v1/hooks/c1/runs?pageSize=${RUN_PAGE_SIZE}`, method: 'GET', body: undefined },
			{ path: '/v1/hook-bindings', method: 'POST', body: { componentId: 'c1', trigger: 'pre_commit' } },
			{ path: '/v1/hook-bindings/b1', method: 'PATCH', body: { componentId: 'c2' } },
			{ path: '/v1/hook-bindings/b1', method: 'DELETE', body: undefined }
		]);
	});
});
