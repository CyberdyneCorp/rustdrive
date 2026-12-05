import { describe, expect, it } from 'vitest';
import type { MetadataDocument } from '$lib/models/metadata/types';
import type { Drive } from '$lib/models/drive/types';
import { FakeMetadataApi } from '$lib/models/metadata/FakeMetadataApi';
import { ApiError } from '$lib/models/problem';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { JsonDocumentVM } from './JsonDocumentVM.svelte';
import { MetadataPanelVM } from './MetadataPanelVM.svelte';
import { SchemaFormVM } from './SchemaFormVM.svelte';

const CONTRACT = {
	type: 'object',
	required: ['status'],
	properties: { status: { enum: ['draft', 'signed'] }, party: { type: 'string' } }
};

function setup(access: Drive['access'] = 'write') {
	const api = new FakeMetadataApi();
	api.addFile('f');
	const drives = { getDrive: async (id: string) => ({ id, access }) as Drive };
	const vm = new MetadataPanelVM({ metadata: api, drives, timers: new FakeTimers() });
	return { api, vm };
}

/** A promise with its resolve function, to answer calls in a chosen order. */
function deferred<T>() {
	let resolve!: (value: T) => void;
	const promise = new Promise<T>((done) => (resolve = done));
	return { promise, resolve };
}

function form(vm: MetadataPanelVM): SchemaFormVM {
	if (!(vm.editor instanceof SchemaFormVM)) throw new Error('not a form');
	return vm.editor;
}

describe('MetadataPanelVM', () => {
	it('lists stored namespaces and, for a writer, the ones with a schema', async () => {
		const { api, vm } = setup();
		api.seed('f', 'ai.summary', { text: 'hi' });
		api.seed('f', 'hook.exif', { iso: 100 });
		await api.registerSchema('legal.contract', CONTRACT);

		await vm.open('f', 'd');

		expect(vm.namespaces).toEqual(['ai.summary', 'hook.exif', 'legal.contract']);
		expect(vm.canWrite).toBe(true);
	});

	it('edits a schema-backed namespace through a form with the enum as a select', async () => {
		const { api, vm } = setup();
		await api.registerSchema('legal.contract', CONTRACT);
		await vm.open('f', 'd');

		await vm.select('legal.contract');
		const status = form(vm).fields.find((f) => f.key === 'status')!;

		expect(status.kind).toBe('enum');
		expect(status.options.map((o) => o.label)).toEqual(['draft', 'signed']);
		expect(vm.current).toBeNull();
	});

	it('disables saving while a required field is cleared', async () => {
		const { api, vm } = setup();
		await api.registerSchema('legal.contract', CONTRACT);
		api.seed('f', 'legal.contract', { status: 'draft', party: 'Acme' });
		await vm.open('f', 'd');
		await vm.select('legal.contract');

		form(vm).set('/status', '');

		expect(form(vm).errorFor('/status')).toBe('Required.');
		expect(vm.canSave).toBe(false);
		await vm.save();
		expect((await api.getDocument('f', 'legal.contract')).doc).toEqual({ status: 'draft', party: 'Acme' });

		form(vm).set('/status', '"signed"');
		expect(vm.canSave).toBe(true);
	});

	it('saves with the ETag it read and starts clean from the stored document', async () => {
		const { api, vm } = setup();
		await api.registerSchema('legal.contract', CONTRACT);
		const stored = api.seed('f', 'legal.contract', { status: 'draft' });
		await vm.open('f', 'd');
		await vm.select('legal.contract');

		form(vm).set('/status', '"signed"');
		await vm.save();

		const saved = await api.getDocument('f', 'legal.contract');
		expect(saved.doc).toEqual({ status: 'signed' });
		expect(saved.etag).not.toBe(stored.etag);
		expect(vm.current?.etag).toBe(saved.etag);
		expect(vm.editor?.dirty).toBe(false);
		expect(vm.canSave).toBe(false);
	});

	it('keeps the input on 412 and offers to reload the latest document', async () => {
		const { api, vm } = setup();
		await api.registerSchema('legal.contract', CONTRACT);
		api.seed('f', 'legal.contract', { status: 'draft' });
		await vm.open('f', 'd');
		await vm.select('legal.contract');
		form(vm).set('/party', 'Mine');
		// Someone else writes first.
		const theirs = await api.putDocument('f', 'legal.contract', { status: 'signed', party: 'Theirs' });

		await vm.save();

		expect(vm.conflict).toBe(true);
		expect(form(vm).inputs['/party']).toBe('Mine');
		expect(vm.errors.error).toBeNull();
		expect((await api.getDocument('f', 'legal.contract')).doc).toEqual(theirs.doc);

		await vm.reload();

		expect(vm.conflict).toBe(false);
		expect(form(vm).inputs['/party']).toBe('Theirs');
		expect(vm.current?.etag).toBe(theirs.etag);
	});

	it('shows 422 violations on the fields their pointers name, keeping the input', async () => {
		const { api, vm } = setup();
		await api.registerSchema('legal.contract', CONTRACT);
		api.validate = () => [
			{ pointer: '/party', message: 'must be a known party' },
			{ pointer: '', message: 'document-level problem' }
		];
		await vm.open('f', 'd');
		await vm.select('legal.contract');
		form(vm).set('/status', '"draft"');
		form(vm).set('/party', 'Nobody');

		await vm.save();

		expect(form(vm).errorFor('/party')).toBe('must be a known party');
		expect(form(vm).otherErrors).toEqual(['Document: document-level problem']);
		expect(form(vm).inputs['/party']).toBe('Nobody');
		expect(vm.current).toBeNull();
	});

	it('uses the JSON editor for a namespace without a schema, and for new namespaces', async () => {
		const { api, vm } = setup();
		await vm.open('f', 'd');

		expect(vm.addNamespace('legal')).toBe(false);
		expect(vm.namespaceError).toContain('two lowercase segments');
		expect(vm.addNamespace('hook.exif')).toBe(false);
		expect(vm.addNamespace(' ai.summary ')).toBe(true);
		await expect.poll(() => vm.editor).toBeInstanceOf(JsonDocumentVM);

		(vm.editor as JsonDocumentVM).set('{"text": "short"}');
		await vm.save();

		expect((await api.getDocument('f', 'ai.summary')).doc).toEqual({ text: 'short' });
		expect(vm.namespaces).toEqual(['ai.summary']);
	});

	it('deletes the selected document with its ETag', async () => {
		const { api, vm } = setup();
		api.seed('f', 'ai.summary', { text: 'x' });
		await vm.open('f', 'd');
		await vm.select('ai.summary');

		await vm.remove();

		expect(await api.listDocuments('f')).toEqual([]);
		expect(vm.selected).toBeNull();
		expect(vm.namespaces).toEqual([]);
	});

	it('is read-only for a viewer: no schema-only namespaces, nothing to save', async () => {
		const { api, vm } = setup('read');
		await api.registerSchema('legal.contract', CONTRACT);
		await api.registerSchema('legal.invoice', CONTRACT);
		api.seed('f', 'legal.contract', { status: 'draft' });
		await vm.open('f', 'd');

		await vm.select('legal.contract');
		form(vm).set('/status', '"signed"');

		expect(vm.namespaces).toEqual(['legal.contract']);
		expect(vm.canWrite).toBe(false);
		expect(vm.editable).toBe(false);
		expect(vm.canSave).toBe(false);
		expect(vm.canDelete).toBe(false);
	});

	it('is read-only for hook and system namespaces', async () => {
		const { api, vm } = setup();
		api.seed('f', 'hook.exif', { iso: 100 });
		await vm.open('f', 'd');
		await vm.select('hook.exif');
		expect(vm.editable).toBe(false);
	});

	it('turns read-only when the server refuses a write (403), keeping the input', async () => {
		const { api, vm } = setup();
		api.seed('f', 'ai.summary', { text: 'x' });
		await vm.open('f'); // A file shared on its own: the drive access is unknown.
		await vm.select('ai.summary');
		api.readOnly.add('f');
		(vm.editor as JsonDocumentVM).set('{"text": "y"}');

		await vm.save();

		expect(vm.canWrite).toBe(false);
		expect(vm.errors.error?.title).toBeDefined();
		expect((vm.editor as JsonDocumentVM).text).toBe('{"text": "y"}');

		await vm.open('f');
		expect(vm.canWrite).toBe(false);
	});

	it('reports an unreadable file as not found', async () => {
		const { vm } = setup();
		await vm.open('missing');
		expect(vm.notFound).toBe(true);
		expect(vm.errors.error).toBeNull();
	});

	it('treats only the file\'s own 404 as not found', async () => {
		const { api, vm } = setup();
		api.listSchemas = () => Promise.reject(new ApiError({ status: 404, title: 'No such route' }));

		await vm.open('f', 'd');

		expect(vm.notFound).toBe(false);
		expect(vm.errors.error?.title).toBe('No such route');
	});

	it('flags a document validated against an older schema version', async () => {
		const { api, vm } = setup();
		await api.registerSchema('legal.contract', CONTRACT);
		api.seed('f', 'legal.contract', { status: 'draft' });
		await api.registerSchema('legal.contract', CONTRACT);
		await vm.open('f', 'd');
		await vm.select('legal.contract');
		expect(vm.schemaUpdate).toEqual({ stored: 1, latest: 2 });
	});

	it('reloads on a metadata change for its file unless the user is editing', async () => {
		const { api, vm } = setup();
		api.seed('f', 'ai.summary', { text: 'x' });
		await vm.open('f', 'd');
		await vm.select('ai.summary');
		await api.putDocument('f', 'ai.summary', { text: 'remote' });
		const change = { kind: 'metadata.updated', fileId: 'f', at: 'now', fields: {} };

		vm.onChanges({ changes: [{ ...change, fileId: 'other' }], resync: false });
		await Promise.resolve();
		expect((vm.editor as JsonDocumentVM).text).toContain('"x"');

		vm.onChanges({ changes: [change], resync: false });
		await expect.poll(() => (vm.editor as JsonDocumentVM).text).toContain('remote');

		(vm.editor as JsonDocumentVM).set('{"text": "mine"}');
		await api.putDocument('f', 'ai.summary', { text: 'again' });
		vm.onChanges({ changes: [change], resync: true });
		await Promise.resolve();
		expect((vm.editor as JsonDocumentVM).text).toBe('{"text": "mine"}');
	});

	it('shows other failures in the error panel', async () => {
		const { api, vm } = setup();
		api.seed('f', 'ai.summary', { text: 'x' });
		await vm.open('f', 'd');
		await vm.select('ai.summary');
		api.putDocument = () => Promise.reject(new ApiError({ status: 503, title: 'Unavailable' }));
		(vm.editor as JsonDocumentVM).set('{}');

		await vm.save();

		expect(vm.errors.error?.title).toBe('Unavailable');
		expect(vm.conflict).toBe(false);
		expect(vm.canWrite).toBe(true);
	});

	it('reads a namespace the list leaves out before editing it, so Save keeps its ETag', async () => {
		const { api, vm } = setup();
		await api.registerSchema('legal.contract', CONTRACT);
		const stored = api.seed('f', 'legal.contract', { status: 'signed', party: 'Acme' });
		api.seed('f', 'ai.summary', { text: 'kept' });
		// The server's list (the metadata expansion) does not have the documents yet.
		api.listDocuments = async () => [];
		await vm.open('f', 'd');

		await vm.select('legal.contract');

		expect(vm.current?.etag).toBe(stored.etag);
		expect(form(vm).inputs['/party']).toBe('Acme');

		expect(vm.addNamespace('ai.summary')).toBe(true);
		await expect.poll(() => vm.current?.etag).toBeDefined();
		expect((vm.editor as JsonDocumentVM).text).toContain('kept');
	});

	it('refuses to create over a document stored after the namespace was read', async () => {
		const { api, vm } = setup();
		await api.registerSchema('legal.contract', CONTRACT);
		await vm.open('f', 'd');
		await vm.select('legal.contract');
		form(vm).set('/status', '"draft"');
		await api.putDocument('f', 'legal.contract', { status: 'signed', party: 'Theirs' });

		await vm.save();

		expect(vm.conflict).toBe(true);
		expect(vm.canSave).toBe(false);
		expect(form(vm).inputs['/status']).toBe('"draft"');
		expect((await api.getDocument('f', 'legal.contract')).doc).toEqual({ status: 'signed', party: 'Theirs' });
	});

	it('ignores a load that answers after a newer one, and clears the old file at once', async () => {
		const { api, vm } = setup();
		api.addFile('g');
		api.seed('f', 'ai.summary', { text: 'from f' });
		api.seed('g', 'ai.notes', { text: 'from g' });
		await vm.open('f', 'd');
		const slow = deferred<MetadataDocument[]>();
		const list = api.listDocuments.bind(api);
		api.listDocuments = (fileId) => (fileId === 'f' ? slow.promise : list(fileId));

		const first = vm.open('f', 'd');
		await vm.open('g', 'd');
		expect(vm.namespaces).toEqual(['ai.notes']);

		slow.resolve(await list('f'));
		await first;

		expect(vm.fileId).toBe('g');
		expect(vm.namespaces).toEqual(['ai.notes']);
	});

	it('shows nothing of the previous file while the next one loads', async () => {
		const { api, vm } = setup();
		api.seed('f', 'ai.summary', { text: 'x' });
		await vm.open('f', 'd');
		api.listDocuments = () => new Promise(() => {});

		void vm.open('g', 'd');

		expect(vm.documents).toEqual([]);
		expect(vm.canWrite).toBe(false);
	});

	it('does not let a load older than a save show the document as it was', async () => {
		const { api, vm } = setup();
		api.seed('f', 'ai.summary', { text: 'old' });
		await vm.open('f', 'd');
		await vm.select('ai.summary');
		const slow = deferred<MetadataDocument[]>();
		const list = api.listDocuments.bind(api);
		const before = await list('f');
		api.listDocuments = () => slow.promise;
		const reload = vm.open('f', 'd');
		(vm.editor as JsonDocumentVM).set('{"text": "new"}');

		await vm.save();
		slow.resolve(before);
		await reload;

		expect((vm.editor as JsonDocumentVM).text).toContain('new');
		expect(vm.current?.etag).toBe((await api.getDocument('f', 'ai.summary')).etag);
	});

	it.each([
		['the drive lookup fails', () => Promise.reject(new ApiError({ status: 503, title: 'Unavailable' }))],
		['the drive grants comment only', async (id: string) => ({ id, access: 'comment' }) as Drive]
	])('stays read-only when %s', async (_, getDrive) => {
		const api = new FakeMetadataApi();
		api.addFile('f');
		await api.registerSchema('legal.contract', CONTRACT);
		const vm = new MetadataPanelVM({ metadata: api, drives: { getDrive }, timers: new FakeTimers() });
		expect(vm.canWrite).toBe(false);

		await vm.open('f', 'd');

		expect(vm.canWrite).toBe(false);
		expect(vm.namespaces).toEqual([]);
	});

	it('stays read-only when the load fails', async () => {
		const { api, vm } = setup();
		api.listSchemas = () => Promise.reject(new ApiError({ status: 503, title: 'Unavailable' }));

		await vm.open('f', 'd');

		expect(vm.errors.error?.title).toBe('Unavailable');
		expect(vm.canWrite).toBe(false);
	});

	it('keeps unsaved input when switching namespaces', async () => {
		const { api, vm } = setup();
		api.seed('f', 'ai.summary', { text: 'x' });
		api.seed('f', 'ai.tags', { tags: [] });
		await vm.open('f', 'd');
		await vm.select('ai.summary');
		(vm.editor as JsonDocumentVM).set('{"text": "draft"}');

		await vm.select('ai.tags');
		expect(vm.hasDraft('ai.summary')).toBe(true);
		await vm.select('ai.summary');

		expect((vm.editor as JsonDocumentVM).text).toBe('{"text": "draft"}');
		expect(vm.canSave).toBe(true);
		await vm.save();
		expect(vm.hasDraft('ai.summary')).toBe(false);
		expect((await api.getDocument('f', 'ai.summary')).doc).toEqual({ text: 'draft' });
	});
});
