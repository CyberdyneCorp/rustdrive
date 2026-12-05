import { describe, expect, it } from 'vitest';
import { FakeMetadataApi } from './FakeMetadataApi';
import { isNamespace, isUserWritable, MAX_METADATA_DOC_BYTES, mergePatch, SchemaViolationError } from './types';

describe('metadata namespaces', () => {
	it.each(['legal.contract', 'ai.summary', 'hook.exif', 'a1.b_2'])('accepts %s', (ns) => {
		expect(isNamespace(ns)).toBe(true);
	});

	it.each(['legal', 'legal.contract.v2', 'Legal.contract', '1legal.x', 'legal._x', 'legal.', `a.${'b'.repeat(127)}`])(
		'rejects %s',
		(ns) => {
			expect(isNamespace(ns)).toBe(false);
		}
	);

	it('keeps hook.* and system.* away from users', () => {
		expect(isUserWritable('legal.contract')).toBe(true);
		expect(isUserWritable('hook.exif')).toBe(false);
		expect(isUserWritable('system.labels')).toBe(false);
	});
});

describe('mergePatch', () => {
	it('merges, removes keys with null, and replaces non-objects (RFC 7396)', () => {
		expect(mergePatch({ status: 'draft', party: 'Acme' }, { status: 'signed', signed_at: '2026-12-01' })).toEqual({
			status: 'signed',
			party: 'Acme',
			signed_at: '2026-12-01'
		});
		expect(mergePatch({ a: { b: 1, c: 2 } }, { a: { c: null, d: 3 } })).toEqual({ a: { b: 1, d: 3 } });
		expect(mergePatch({ a: [1, 2] }, { a: [3] })).toEqual({ a: [3] });
		expect(mergePatch({ a: 1 }, ['x'])).toEqual(['x']);
	});
});

describe('FakeMetadataApi', () => {
	function setup() {
		const api = new FakeMetadataApi();
		api.addFile('f');
		return api;
	}

	it('writes, reads, merge-patches and deletes with ETags', async () => {
		const api = setup();
		const written = await api.putDocument('f', 'legal.contract', { status: 'draft', party: 'Acme' });
		const patched = await api.patchDocument('f', 'legal.contract', { status: 'signed' }, written.etag);

		expect(patched.doc).toEqual({ status: 'signed', party: 'Acme' });
		expect(patched.etag).not.toBe(written.etag);
		await expect(api.patchDocument('f', 'legal.contract', { status: 'x' }, written.etag)).rejects.toMatchObject({ status: 412 });
		await api.deleteDocument('f', 'legal.contract', patched.etag);
		await expect(api.getDocument('f', 'legal.contract')).rejects.toMatchObject({ status: 404 });
	});

	it('answers 400, 403, 404 and 413 as the server does, keeping the old document', async () => {
		const api = setup();
		await api.putDocument('f', 'legal.contract', { status: 'draft' });

		await expect(api.putDocument('f', 'legal.contract.v2', {})).rejects.toMatchObject({ status: 400 });
		await expect(api.putDocument('f', 'hook.exif', {})).rejects.toMatchObject({ status: 403 });
		await expect(api.putDocument('f', 'system.labels', {})).rejects.toMatchObject({ status: 403 });
		await expect(api.getDocument('f', 'system.labels')).rejects.toMatchObject({ status: 404 });
		await expect(api.listDocuments('other')).rejects.toMatchObject({ status: 404 });
		const huge = { text: 'x'.repeat(MAX_METADATA_DOC_BYTES) };
		await expect(api.putDocument('f', 'legal.contract', huge)).rejects.toMatchObject({ status: 413 });
		api.readOnly.add('f');
		await expect(api.putDocument('f', 'legal.contract', {})).rejects.toMatchObject({ status: 403 });

		expect((await api.getDocument('f', 'legal.contract')).doc).toEqual({ status: 'draft' });
	});

	it('validates against the latest schema and records its version', async () => {
		const api = setup();
		const old = await api.putDocument('f', 'legal.contract', { status: 'draft' });
		await api.registerSchema('legal.contract', { type: 'object' });
		const v2 = await api.registerSchema('legal.contract', { type: 'object', required: ['status'] });
		api.validate = (doc) => (doc.status === 'maybe' ? [{ pointer: '/status', message: 'not one of draft, signed' }] : []);

		expect(old.schemaVersion).toBeNull();
		expect(v2.version).toBe(2);
		const error = await api.putDocument('f', 'legal.contract', { status: 'maybe' }).catch((e: unknown) => e);
		expect(error).toBeInstanceOf(SchemaViolationError);
		expect(error).toMatchObject({ status: 422, problem: { code: 'schema_violation' }, violations: [{ pointer: '/status' }] });
		expect((await api.putDocument('f', 'legal.contract', { status: 'signed' })).schemaVersion).toBe(2);
		api.admin = false;
		await expect(api.registerSchema('legal.contract', {})).rejects.toMatchObject({ status: 403 });
	});
});
