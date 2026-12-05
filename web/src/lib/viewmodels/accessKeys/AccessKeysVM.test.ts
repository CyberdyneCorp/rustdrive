import { describe, expect, it } from 'vitest';
import { FakeAccessKeysService } from '$lib/models/accessKeys/FakeAccessKeysService';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { ApiError } from '$lib/models/problem';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { accessKeyDraftProblem, AccessKeysVM, EMPTY_ACCESS_KEY_DRAFT } from './AccessKeysVM.svelte';

const NOW = Date.parse('2026-12-05T10:00:00Z');
const ENDPOINTS = { s3Url: 'https://s3.drive.example', davUrl: 'https://dav.drive.example/dav/' };

function setup(roles: string[] = ['member']) {
	const service = new FakeAccessKeysService();
	service.me = { ...service.me, roles };
	const files = new FakeDriveApi();
	const copied: string[] = [];
	const vm = new AccessKeysVM({
		service,
		files,
		clipboard: { writeText: async (text) => void copied.push(text) },
		endpoints: ENDPOINTS,
		now: () => NOW,
		timers: new FakeTimers()
	});
	return { service, files, copied, vm };
}

describe('accessKeyDraftProblem', () => {
	it('needs a label and a whole positive number of days', () => {
		expect(accessKeyDraftProblem({ ...EMPTY_ACCESS_KEY_DRAFT, label: 'rclone' })).toBeNull();
		expect(accessKeyDraftProblem({ ...EMPTY_ACCESS_KEY_DRAFT, label: '   ' })).toMatch(/label/);
		expect(accessKeyDraftProblem({ ...EMPTY_ACCESS_KEY_DRAFT, label: 'x', expiresInDays: 0 })).toMatch(/days/);
		expect(accessKeyDraftProblem({ ...EMPTY_ACCESS_KEY_DRAFT, label: 'x', expiresInDays: 1.5 })).toMatch(/days/);
		expect(accessKeyDraftProblem({ ...EMPTY_ACCESS_KEY_DRAFT, label: 'x', expiresInDays: Number.NaN })).toBeNull();
	});
});

describe('AccessKeysVM', () => {
	it('lists the caller credentials newest first and offers create to a member', async () => {
		const { vm, service } = setup();
		await service.create({ kind: 's3', label: 'old' });
		await service.create({ kind: 'webdav', label: 'new' });

		await vm.open();

		expect(vm.loaded).toBe(true);
		expect(vm.canCreate).toBe(true);
		expect(vm.keys.map((k) => k.label)).toEqual(['new', 'old']);
	});

	it('names root folders, and marks one that can no longer be opened', async () => {
		const { vm, service, files } = setup();
		const drive = files.addDrive('Team');
		const projects = files.addFolder(drive.rootId, 'Projects');
		service.readable.set(projects.id, 'folder');
		service.readable.set('gone', 'folder');
		await service.create({ kind: 's3', label: 'a', rootId: projects.id });
		await service.create({ kind: 's3', label: 'b', rootId: 'gone' });

		await vm.open();

		expect(vm.rootNames).toEqual({ [projects.id]: 'Projects', gone: null });
		expect(vm.errors.error).toBeNull();
	});

	it('guest mode: hides create, and a direct attempt shows the API 403', async () => {
		const { vm, service } = setup(['guest']);
		await vm.open();
		expect(vm.canCreate).toBe(false);

		vm.openCreate();
		vm.draft.label = 'sneaky';
		expect(await vm.create()).toBe(false);

		expect(vm.errors.error?.status).toBe(403);
		expect(service.keys).toEqual([]);
		expect(vm.created).toBeNull();
	});

	it('keeps create hidden when the caller cannot be determined, but still lists the keys', async () => {
		const { vm, service } = setup();
		await service.create({ kind: 's3', label: 'rclone' });
		service.failNext.set('caller', new ApiError({ status: 503, code: 'service_unavailable', title: 'Unavailable.' }));
		await vm.open();
		expect(vm.canCreate).toBe(false);
		expect(vm.errors.error?.status).toBe(503);
		expect(vm.loaded).toBe(true);
		expect(vm.keys.map((k) => k.label)).toEqual(['rclone']);
	});

	it('offers create but reports the error when only the list fails', async () => {
		const { vm, service } = setup();
		service.failNext.set('list', new ApiError({ status: 503, code: 'service_unavailable', title: 'Unavailable.' }));
		await vm.open();
		expect(vm.canCreate).toBe(true);
		expect(vm.loaded).toBe(false);
		expect(vm.errors.error?.status).toBe(503);
	});

	it('drops the secret of a create that resolves after the dialog closed', async () => {
		const { vm, service } = setup();
		let release!: () => void;
		const gate = new Promise<void>((resolve) => (release = resolve));
		const create = service.create.bind(service);
		service.create = async (request) => {
			await gate;
			return create(request);
		};
		await vm.open();
		vm.openCreate();
		vm.draft.label = 'late';

		const pending = vm.create();
		vm.closeCreate();
		release();

		expect(await pending).toBe(false);
		expect(vm.created).toBeNull();
		expect(vm.dialogOpen).toBe(false);
		expect(vm.keys.map((k) => k.label)).toEqual(['late']);
		expect(JSON.stringify({ keys: vm.keys, draft: vm.draft, created: vm.created })).not.toContain(service.secrets[0]!);

		vm.openCreate();
		expect(vm.created).toBeNull();
	});

	it('creates an S3 key with scope and expiry and shows the secret once with the endpoint', async () => {
		const { vm, service, copied } = setup();
		service.readable.set('f1', 'folder');
		await vm.open();
		vm.openCreate();
		vm.draft = { kind: 's3', label: ' backup ', readOnly: true, root: { id: 'f1', name: 'Projects' }, expiresInDays: 7 };

		expect(await vm.create()).toBe(true);

		const secret = service.secrets[0]!;
		expect(service.keys[0]).toMatchObject({ label: 'backup', readOnly: true, rootId: 'f1', expiresAt: '2026-12-12T10:00:00.000Z' });
		expect(vm.created).toMatchObject({ secret, connectionUrl: ENDPOINTS.s3Url });
		expect(vm.keys[0]!.id).toBe(service.keys[0]!.id);
		expect(vm.rootNames.f1).toBe('Projects');
		await vm.copy();
		expect(copied).toEqual([secret]);
		expect(vm.copied).toBe(true);
	});

	it('shows the WebDAV mount URL with an app password, or none when unpublished', async () => {
		const { vm } = setup();
		vm.openCreate();
		vm.draft = { ...EMPTY_ACCESS_KEY_DRAFT, kind: 'webdav', label: 'finder' };
		await vm.create();
		expect(vm.created?.connectionUrl).toBe(ENDPOINTS.davUrl);

		const bare = new AccessKeysVM({ service: new FakeAccessKeysService(), files: new FakeDriveApi(), clipboard: { writeText: async () => undefined }, endpoints: {} });
		bare.openCreate();
		bare.draft.label = 'x';
		await bare.create();
		expect(bare.created?.connectionUrl).toBeNull();
	});

	it('clears the secret when the dialog closes; reloading never brings it back', async () => {
		const { vm, service } = setup();
		await vm.open();
		vm.openCreate();
		vm.draft = { ...EMPTY_ACCESS_KEY_DRAFT, kind: 'webdav', label: 'finder' };
		await vm.create();
		const secret = service.secrets[0]!;

		vm.closeCreate();
		expect(vm.created).toBeNull();
		expect(vm.dialogOpen).toBe(false);
		expect(vm.draft).toEqual(EMPTY_ACCESS_KEY_DRAFT);

		await vm.open();
		vm.openCreate();
		expect(JSON.stringify({ keys: vm.keys, draft: vm.draft, created: vm.created, rootNames: vm.rootNames })).not.toContain(secret);
	});

	it('refuses an invalid draft without calling the API', async () => {
		const { vm, service } = setup();
		vm.openCreate();
		expect(await vm.create()).toBe(false);
		expect(vm.formError).toMatch(/label/);
		expect(service.calls).not.toContain('create');
	});

	it('shows a root the caller cannot read as the API 404, and creates nothing', async () => {
		const { vm, service } = setup();
		vm.openCreate();
		vm.draft = { ...EMPTY_ACCESS_KEY_DRAFT, label: 'x', root: { id: 'hidden', name: 'Hidden' } };
		expect(await vm.create()).toBe(false);
		expect(vm.errors.error?.status).toBe(404);
		expect(service.keys).toEqual([]);
	});

	it('revokes after confirmation; the key leaves the list once the API confirms', async () => {
		const { vm, service } = setup();
		await service.create({ kind: 's3', label: 'keep' });
		await service.create({ kind: 's3', label: 'drop' });
		await vm.open();
		const drop = vm.keys[0]!;

		vm.askRevoke(drop);
		vm.cancelRevoke();
		expect(vm.confirming).toBeNull();
		expect(service.calls).not.toContain('revoke');

		vm.askRevoke(drop);
		service.failNext.set('revoke', new ApiError({ status: 503, code: 'service_unavailable', title: 'Unavailable.' }));
		await vm.confirmRevoke();
		expect(vm.keys.map((k) => k.label)).toEqual(['drop', 'keep']);
		expect(vm.confirming).toEqual(drop);

		await vm.confirmRevoke();
		expect(vm.keys.map((k) => k.label)).toEqual(['keep']);
		expect(service.keys.map((k) => k.label)).toEqual(['keep']);
		expect(vm.confirming).toBeNull();
	});

	it('drops a credential already revoked elsewhere when revoke answers 404', async () => {
		const { vm, service } = setup();
		await service.create({ kind: 's3', label: 'gone' });
		await vm.open();
		await service.revoke(vm.keys[0]!.id);

		vm.askRevoke(vm.keys[0]!);
		await vm.confirmRevoke();

		expect(vm.keys).toEqual([]);
		expect(vm.confirming).toBeNull();
		expect(vm.errors.error).toBeNull();
	});
});
