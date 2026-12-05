import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { apiErrorFromResponse } from '../problem';
import { httpMetadataApi } from './httpMetadataApi';
import { SchemaViolationError } from './types';

interface Sent {
	method: string;
	path: string;
	headers: Headers;
	body?: unknown;
}

const DOC = {
	namespace: 'legal.contract',
	doc: { status: 'draft' },
	etag: '"e1"',
	updatedBy: 'ada',
	updatedAt: '2026-12-05T10:00:00Z'
};

const json = (body: unknown, status = 200) =>
	new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

/** An ApiFetch that records requests and answers them with `answer`, failing like createApiFetch on non-2xx. */
function recordingApi(answer: (path: string) => Response) {
	const sent: Sent[] = [];
	const api: ApiFetch = async (path, init) => {
		const body = typeof init?.body === 'string' ? JSON.parse(init.body) : undefined;
		sent.push({ method: init?.method ?? 'GET', path, headers: new Headers(init?.headers), body });
		const response = answer(path);
		if (!response.ok) throw await apiErrorFromResponse(response);
		return response;
	};
	return { api, sent };
}

describe('httpMetadataApi', () => {
	it('reads one document, mapping an absent schemaVersion to null', async () => {
		const { api, sent } = recordingApi(() => json(DOC));

		const doc = await httpMetadataApi(api).getDocument('f 1', 'legal.contract');

		expect(doc).toEqual({ ...DOC, schemaVersion: null });
		expect(sent[0]).toMatchObject({ method: 'GET', path: '/v1/files/f%201/metadata/legal.contract' });
	});

	it('lists the namespaces of the metadata expansion with their ETags', async () => {
		const { api, sent } = recordingApi((path) =>
			path.includes('/metadata/')
				? json({ ...DOC, namespace: path.split('/').pop(), schemaVersion: 2 })
				: json({ id: 'f1', metadata: { 'legal.contract': {}, 'ai.summary': {} } })
		);

		const docs = await httpMetadataApi(api).listDocuments('f1');

		expect(sent.map((s) => s.path)).toEqual([
			'/v1/files/f1?fields=metadata',
			'/v1/files/f1/metadata/ai.summary',
			'/v1/files/f1/metadata/legal.contract'
		]);
		expect(docs.map((d) => [d.namespace, d.etag, d.schemaVersion])).toEqual([
			['ai.summary', '"e1"', 2],
			['legal.contract', '"e1"', 2]
		]);
	});

	it('leaves out a document deleted between the expansion and its read', async () => {
		const { api } = recordingApi((path) => {
			if (path.endsWith('/ai.summary')) return json({ title: 'Not found', status: 404, code: 'not_found' }, 404);
			if (path.includes('/metadata/')) return json(DOC);
			return json({ id: 'f1', metadata: { 'legal.contract': {}, 'ai.summary': {} } });
		});

		const docs = await httpMetadataApi(api).listDocuments('f1');

		expect(docs.map((d) => d.namespace)).toEqual(['legal.contract']);
	});

	it('rejects with the file\'s own 404', async () => {
		const { api } = recordingApi(() => json({ title: 'Not found', status: 404, code: 'not_found' }, 404));
		await expect(httpMetadataApi(api).listDocuments('f1')).rejects.toMatchObject({ status: 404 });
	});

	it('lists nothing while the server sends no expansion', async () => {
		const { api } = recordingApi(() => json({ id: 'f1', metadata: null }));
		expect(await httpMetadataApi(api).listDocuments('f1')).toEqual([]);
	});

	it('writes with If-Match and the right content types', async () => {
		const { api, sent } = recordingApi(() => json(DOC));
		const metadata = httpMetadataApi(api);

		await metadata.putDocument('f1', 'legal.contract', { status: 'draft' }, '"e0"');
		await metadata.patchDocument('f1', 'legal.contract', { status: null });
		await metadata.deleteDocument('f1', 'legal.contract', '"e1"');

		expect(sent.map((s) => [s.method, s.headers.get('content-type'), s.headers.get('if-match'), s.body])).toEqual([
			['PUT', 'application/json', '"e0"', { status: 'draft' }],
			['PATCH', 'application/merge-patch+json', null, { status: null }],
			['DELETE', null, '"e1"', undefined]
		]);
	});

	it('turns a 422 schema_violation into SchemaViolationError with its violations', async () => {
		const problem = {
			title: 'The document does not match its schema.',
			status: 422,
			code: 'schema_violation',
			violations: [{ pointer: '/status', message: 'not one of draft, signed' }, { bogus: true }]
		};
		const { api } = recordingApi(() => json(problem, 422));

		const error = await httpMetadataApi(api).putDocument('f1', 'legal.contract', { status: 'x' }).catch((e: unknown) => e);

		expect(error).toBeInstanceOf(SchemaViolationError);
		expect(error).toMatchObject({ status: 422, violations: [{ pointer: '/status', message: 'not one of draft, signed' }] });
	});

	it('passes other failures through', async () => {
		const { api } = recordingApi(() => json({ title: 'Stale', status: 412, code: 'precondition_failed' }, 412));
		const error = await httpMetadataApi(api).putDocument('f1', 'legal.contract', {}, '"old"').catch((e: unknown) => e);
		expect(error).not.toBeInstanceOf(SchemaViolationError);
		expect(error).toMatchObject({ status: 412, problem: { code: 'precondition_failed' } });
	});

	it('pages through the schemas and registers new versions', async () => {
		const schema = { namespace: 'legal.contract', version: 1, schema: { type: 'object' }, createdBy: 'root', createdAt: 'now' };
		const { api, sent } = recordingApi((path) =>
			path === '/v1/metadata-schemas?pageToken=p2'
				? json({ schemas: [{ ...schema, namespace: 'ai.summary' }], nextPageToken: null })
				: json(path === '/v1/metadata-schemas' && sent.length === 1 ? { schemas: [schema], nextPageToken: 'p2' } : { ...schema, version: 2 })
		);
		const metadata = httpMetadataApi(api);

		const schemas = await metadata.listSchemas();
		const registered = await metadata.registerSchema('legal.contract', { type: 'object' });

		expect(schemas.map((s) => s.namespace)).toEqual(['legal.contract', 'ai.summary']);
		expect(schemas[0]).toEqual({ namespace: 'legal.contract', version: 1, schema: { type: 'object' }, createdAt: 'now' });
		expect(registered.version).toBe(2);
		expect(sent[2]).toMatchObject({ method: 'POST', path: '/v1/metadata-schemas', body: { namespace: 'legal.contract', schema: { type: 'object' } } });
	});
});
