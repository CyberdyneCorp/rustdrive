import { describe, expect, it } from 'vitest';
import type { Schema } from '$lib/api/generated';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { ApiError } from '$lib/models/problem';
import { FakeSharingApi } from '$lib/models/sharing/FakeSharingApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { ShareDialogVM } from './ShareDialogVM.svelte';

function setup(options: { me?: string | null; driveAccess?: Schema<'Access'>; onManageable?: (fileId: string) => Promise<void> } = {}) {
	const files = new FakeDriveApi();
	const drive = files.addDrive('My Drive', 'read');
	const folder = files.addFolder(drive.rootId, 'Projects');
	const file = files.addFile(folder.id, 'plan.txt');
	const sharing = new FakeSharingApi();
	const own = sharing.addGrant(file.id, { type: 'user', id: 'ada' }, 'owner');
	const vm = new ShareDialogVM({
		sharing,
		files,
		me: options.me === undefined ? 'ada' : options.me,
		driveAccess: options.driveAccess,
		onManageable: options.onManageable,
		timers: new FakeTimers()
	});
	return { files, folder, file, sharing, own, vm };
}

const grants = (vm: ShareDialogVM) => vm.permissions.map((p) => `${p.subject.type}:${p.subject.id}:${p.role}${p.inheritedFrom ? '^' : ''}`);

describe('ShareDialogVM', () => {
	it('lists direct grants, then inherited ones named after the folder they come from', async () => {
		const { vm, sharing, file, folder } = setup();
		sharing.addGrant(file.id, { type: 'group', id: 'g1' }, 'editor', folder.id);
		sharing.addGrant(file.id, { type: 'org', id: 'acme' }, 'viewer', 'unreadable-folder');

		await vm.open(file.id);

		expect(vm.file?.name).toBe('plan.txt');
		expect(vm.direct.map((p) => p.subject.id)).toEqual(['ada']);
		expect(vm.inherited.map((p) => vm.sourceName(p))).toEqual(['Projects', 'a parent folder']);
	});

	it('gives the owner the controls and everyone else a read-only list', async () => {
		const owner = setup();
		await owner.vm.open(owner.file.id);
		expect(owner.vm.canManage).toBe(true);

		const viewer = setup({ me: 'grace' });
		await viewer.vm.open(viewer.file.id);
		expect(viewer.vm.canManage).toBe(false);

		const organizer = setup({ me: 'grace', driveAccess: 'manage' });
		await organizer.vm.open(organizer.file.id);
		expect(organizer.vm.canManage).toBe(true);
	});

	it('adds a collaborator to the list without a reload', async () => {
		const { vm, sharing, file } = setup();
		await vm.open(file.id);
		const loads = sharing.calls.filter((c) => c.startsWith('listPermissions')).length;

		expect(await vm.grant({ type: 'user', id: ' grace ' }, 'editor')).toBe(true);

		expect(grants(vm)).toEqual(['user:grace:editor', 'user:ada:owner']);
		expect(sharing.calls.filter((c) => c.startsWith('listPermissions'))).toHaveLength(loads);
		expect(sharing.calls).toContain(`grant:${file.id}:user:grace:editor`);
	});

	it('changes the role of an existing grantee in place when granting again', async () => {
		const { vm, file } = setup();
		await vm.open(file.id);
		await vm.grant({ type: 'user', id: 'grace' }, 'viewer');
		await vm.grant({ type: 'user', id: 'grace' }, 'editor');
		expect(grants(vm)).toEqual(['user:grace:editor', 'user:ada:owner']);
	});

	it('never sends a role the subject cannot hold, or an empty subject', async () => {
		const { vm, sharing, file } = setup();
		await vm.open(file.id);

		expect(await vm.grant({ type: 'org', id: 'acme' }, 'editor')).toBe(false);
		expect(await vm.grant({ type: 'user', id: '  ' }, 'viewer')).toBe(false);
		expect(sharing.calls.some((c) => c.startsWith('grant'))).toBe(false);
	});

	it('changes a role and revokes a grant', async () => {
		const { vm, sharing, file } = setup();
		const grace = sharing.addGrant(file.id, { type: 'user', id: 'grace' }, 'viewer');
		await vm.open(file.id);

		await vm.changeRole(vm.permissions.find((p) => p.id === grace.id)!, 'commenter');
		expect(grants(vm)).toContain('user:grace:commenter');

		await vm.revoke(vm.permissions.find((p) => p.id === grace.id)!);
		expect(grants(vm)).toEqual(['user:ada:owner']);
		expect(vm.conflict).toBeNull();
	});

	it('shows the 409 detail as its error state and keeps the grant when revoking the last owner', async () => {
		const { vm, file, own } = setup();
		await vm.open(file.id);

		await vm.revoke(vm.permissions[0]!);

		expect(vm.conflict).toBe('Transfer ownership before you remove the last owner.');
		expect(vm.errors.error).toBeNull();
		expect(vm.permissions.map((p) => p.id)).toEqual([own.id]);

		await vm.changeRole(vm.permissions[0]!, 'editor');
		expect(vm.conflict).toBe('Transfer ownership before you remove the last owner.');
		expect(grants(vm)).toEqual(['user:ada:owner']);

		vm.dismissConflict();
		expect(vm.conflict).toBeNull();
	});

	it('falls back to the problem title for a 409 without detail', async () => {
		const { vm, sharing, file } = setup();
		await vm.open(file.id);
		sharing.failNext.set('revoke', new ApiError({ status: 409, code: 'conflict', title: 'Changed meanwhile.' }));

		await vm.revoke(vm.permissions[0]!);

		expect(vm.conflict).toBe('Changed meanwhile.');
	});

	it('keeps the list and shows other failures in the error panel, with a retry for 503', async () => {
		const { vm, sharing, file } = setup();
		await vm.open(file.id);
		sharing.failNext.set('grant', new ApiError({ status: 503, code: 'unavailable', title: 'Try again shortly.' }));

		expect(await vm.grant({ type: 'user', id: 'grace' }, 'viewer')).toBe(false);

		expect(vm.conflict).toBeNull();
		expect(vm.errors.error).toMatchObject({ status: 503, retryable: true });
		expect(grants(vm)).toEqual(['user:ada:owner']);

		await vm.errors.retry();
		expect(grants(vm)).toEqual(['user:grace:viewer', 'user:ada:owner']);
	});

	it('transfers ownership and reloads the grants', async () => {
		const { vm, file } = setup();
		await vm.open(file.id);

		expect(await vm.transferOwnership('grace', 'viewer')).toBe(true);

		expect(grants(vm).sort()).toEqual(['user:ada:viewer', 'user:grace:owner']);
		expect(vm.canManage).toBe(false);
	});

	it('pages through a long list', async () => {
		const { vm, sharing, file } = setup();
		sharing.addGrant(file.id, { type: 'user', id: 'grace' }, 'viewer');
		sharing.pageSize = 1;
		await vm.open(file.id);
		expect(vm.permissions).toHaveLength(1);

		await vm.loadMore();

		expect(vm.permissions).toHaveLength(2);
		expect(vm.nextPageToken).toBeUndefined();
	});

	it('shows not found for a node the caller cannot read', async () => {
		const { vm } = setup();
		await vm.open('missing');
		expect(vm.notFound).toBe(true);
		expect(vm.permissions).toEqual([]);
	});

	it('loads the links once the caller turns out to manage the node, also after a retry', async () => {
		const managed: string[] = [];
		const { vm, sharing, file, folder } = setup({ onManageable: async (id) => void managed.push(id) });
		sharing.addGrant(file.id, { type: 'group', id: 'g1' }, 'editor', folder.id);
		sharing.failNext.set('listPermissions', new ApiError({ status: 503, code: 'unavailable', title: 'Try again shortly.' }));

		await vm.open(file.id);
		expect(vm.canManage).toBe(false);
		expect(managed).toEqual([]);

		await vm.errors.retry();

		expect(vm.canManage).toBe(true);
		expect(managed).toEqual([file.id]);
		expect(vm.inherited.map((p) => vm.sourceName(p))).toEqual(['Projects']);

		await vm.open(file.id);
		expect(managed).toEqual([file.id]);
	});

	it('loads the links when the owner grant shows up on a later page', async () => {
		const managed: string[] = [];
		const { vm, sharing, file } = setup({ onManageable: async (id) => void managed.push(id) });
		sharing.addGrant(file.id, { type: 'user', id: 'grace' }, 'viewer');
		sharing.pageSize = 1;

		await vm.open(file.id);
		expect(managed).toEqual([]);

		await vm.loadMore();
		expect(managed).toEqual([file.id]);
	});

	it('never sends the transfer again when retrying the reload after it', async () => {
		const { vm, sharing, file } = setup();
		await vm.open(file.id);
		const unavailable = new ApiError({ status: 503, code: 'unavailable', title: 'Try again shortly.' });
		const listPermissions = sharing.listPermissions.bind(sharing);
		let failReload = true;
		sharing.listPermissions = async (id, token) => {
			if (failReload && sharing.calls.some((c) => c.startsWith('transferOwnership'))) {
				failReload = false;
				throw unavailable;
			}
			return listPermissions(id, token);
		};

		expect(await vm.transferOwnership('grace', 'viewer')).toBe(true);
		expect(vm.errors.error).toMatchObject({ status: 503, retryable: true });

		await vm.errors.retry();

		expect(sharing.calls.filter((c) => c.startsWith('transferOwnership'))).toHaveLength(1);
		expect(grants(vm).sort()).toEqual(['user:ada:viewer', 'user:grace:owner']);
		expect(vm.errors.error).toBeNull();
	});
});
