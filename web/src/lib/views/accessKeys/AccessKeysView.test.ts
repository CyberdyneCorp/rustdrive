/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeAccessKeysService } from '$lib/models/accessKeys/FakeAccessKeysService';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import type { DriveFile, ListOptions, Page } from '$lib/models/drive/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { AccessKeysVM } from '$lib/viewmodels/accessKeys/AccessKeysVM.svelte';
import AccessKeysView from './AccessKeysView.svelte';

const ENDPOINTS = { s3Url: 'https://s3.drive.example', davUrl: 'https://dav.drive.example/dav/' };

/** Lists only the folders the caller can read, as the server does. */
class ReadableOnlyDriveApi extends FakeDriveApi {
	readonly unreadable = new Set<string>();

	override async listChildren(parentId: string, options?: ListOptions): Promise<Page<DriveFile>> {
		const page = await super.listChildren(parentId, options);
		return { ...page, items: page.items.filter((file) => !this.unreadable.has(file.id)) };
	}
}

async function setup(roles: string[] = ['member']) {
	const service = new FakeAccessKeysService();
	service.me = { ...service.me, roles };
	const files = new ReadableOnlyDriveApi();
	const copied: string[] = [];
	const vm = new AccessKeysVM({
		service,
		files,
		clipboard: { writeText: async (text) => void copied.push(text) },
		endpoints: ENDPOINTS,
		now: () => Date.parse('2026-12-05T10:00:00Z'),
		timers: new FakeTimers()
	});
	return { service, files, copied, vm, user: userEvent.setup() };
}

async function renderOpened(vm: AccessKeysVM) {
	await vm.open();
	return render(AccessKeysView, { vm });
}

describe('AccessKeysView', () => {
	it('lists credentials with kind, scope, expiry and last use, never a secret', async () => {
		const { service, vm } = await setup();
		service.readable.set('f1', 'folder');
		const created = await service.create({ kind: 'webdav', label: 'Finder', readOnly: true, rootId: 'f1', expiresAt: '2027-01-01T00:00:00Z' });
		await renderOpened(vm);

		const row = screen.getByTestId('access-key');
		expect(row).toHaveTextContent('Finder');
		expect(row).toHaveTextContent('WebDAV app password');
		expect(row).toHaveTextContent('Read-only');
		expect(row).toHaveTextContent('Never used');
		expect(row).toHaveTextContent(created.key.id);
		expect(document.body).not.toHaveTextContent(created.secret);
	});

	it('hides create actions from a guest', async () => {
		const { vm } = await setup(['guest']);
		await renderOpened(vm);
		expect(screen.queryByRole('button', { name: 'New credential' })).toBeNull();
		expect(screen.getByText('You have no access keys or app passwords.')).toBeInTheDocument();
	});

	it('creates an S3 key, shows its secret and endpoint once, and forgets it on close', async () => {
		const { service, vm, user, copied } = await setup();
		await renderOpened(vm);

		await user.click(screen.getByRole('button', { name: 'New credential' }));
		const dialog = screen.getByRole('dialog', { name: 'New credential' });
		await user.type(within(dialog).getByLabelText('Label'), 'backup');
		await user.click(within(dialog).getByLabelText('Read-only'));
		await user.click(within(dialog).getByRole('button', { name: 'Create' }));

		const secret = service.secrets[0]!;
		const shown = screen.getByRole('dialog', { name: 'Credential created' });
		expect(within(shown).getByLabelText('Secret access key')).toHaveValue(secret);
		expect(within(shown).getByTestId('connection-url')).toHaveTextContent(ENDPOINTS.s3Url);
		expect(within(shown).getByText(/shown only now and never again/)).toBeInTheDocument();
		expect(service.keys[0]).toMatchObject({ label: 'backup', readOnly: true, kind: 's3' });
		await user.click(within(shown).getByRole('button', { name: 'Copy secret' }));
		expect(copied).toEqual([secret]);

		await user.click(within(shown).getByRole('button', { name: 'Done' }));
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(screen.getByTestId('access-key')).toHaveTextContent('backup');
		expect(document.body.innerHTML).not.toContain(secret);
		expect(vm.created).toBeNull();
	});

	it('creates a WebDAV app password and shows the username and mount URL', async () => {
		const { service, vm, user } = await setup();
		await renderOpened(vm);

		await user.click(screen.getByRole('button', { name: 'New credential' }));
		await user.click(screen.getByLabelText('WebDAV app password'));
		await user.type(screen.getByLabelText('Label'), 'Finder');
		await user.click(screen.getByRole('button', { name: 'Create' }));

		expect(screen.getByLabelText('App password')).toHaveValue(service.secrets[0]);
		expect(screen.getByTestId('created-key-id')).toHaveTextContent(service.keys[0]!.id);
		expect(screen.getByTestId('connection-url')).toHaveTextContent(ENDPOINTS.davUrl);
		await user.keyboard('{Escape}');
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(vm.created).toBeNull();
	});

	it('offers only readable folders in the root picker and sends the chosen one', async () => {
		const { service, files, vm, user } = await setup();
		const drive = files.addDrive('Team', 'write', 'shared');
		const projects = files.addFolder(drive.rootId, 'Projects');
		const board = files.addFolder(drive.rootId, 'Board');
		files.addFile(drive.rootId, 'notes.txt');
		files.unreadable.add(board.id);
		service.readable.set(projects.id, 'folder');
		await renderOpened(vm);

		await user.click(screen.getByRole('button', { name: 'New credential' }));
		await user.type(screen.getByLabelText('Label'), 'projects only');
		await user.click(screen.getByRole('button', { name: 'Choose folder' }));
		await user.selectOptions(await screen.findByLabelText('Drive'), 'Team');

		const picker = screen.getByRole('group', { name: 'Choose a root folder' });
		await within(picker).findByRole('button', { name: 'Projects' });
		expect(within(picker).queryByRole('button', { name: 'Board' })).toBeNull();
		expect(within(picker).queryByRole('button', { name: 'notes.txt' })).toBeNull();
		await user.click(within(picker).getByRole('button', { name: 'Projects' }));
		await user.click(within(picker).getByRole('button', { name: 'Use this folder' }));

		expect(screen.getByTestId('draft-root')).toHaveTextContent('Projects');
		await user.click(screen.getByRole('button', { name: 'Create' }));
		expect(service.keys[0]).toMatchObject({ rootId: projects.id });
	});

	it('shows the form error for a missing label without calling the API', async () => {
		const { service, vm, user } = await setup();
		await renderOpened(vm);
		await user.click(screen.getByRole('button', { name: 'New credential' }));
		await user.click(screen.getByRole('button', { name: 'Create' }));
		expect(screen.getByRole('alert')).toHaveTextContent(/label/);
		expect(service.calls).not.toContain('create');
	});

	it('revokes a credential after confirmation', async () => {
		const { service, vm, user } = await setup();
		await service.create({ kind: 's3', label: 'keep' });
		await service.create({ kind: 's3', label: 'old laptop' });
		await renderOpened(vm);

		await user.click(screen.getByRole('button', { name: 'Revoke old laptop' }));
		const confirm = screen.getByRole('alertdialog', { name: 'Revoke credential' });
		await user.click(within(confirm).getByRole('button', { name: 'Cancel' }));
		expect(screen.getAllByTestId('access-key')).toHaveLength(2);

		await user.click(screen.getByRole('button', { name: 'Revoke old laptop' }));
		await user.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Revoke' }));

		const rows = screen.getAllByTestId('access-key');
		expect(rows).toHaveLength(1);
		expect(rows[0]).toHaveTextContent('keep');
		expect(service.keys.map((k) => k.label)).toEqual(['keep']);
	});

	it('moves focus into the revoke confirmation, and Escape cancels it', async () => {
		const { service, vm, user } = await setup();
		await service.create({ kind: 's3', label: 'old laptop' });
		await renderOpened(vm);

		await user.click(screen.getByRole('button', { name: 'Revoke old laptop' }));
		const confirm = screen.getByRole('alertdialog', { name: 'Revoke credential' });
		expect(within(confirm).getByRole('button', { name: 'Cancel' })).toHaveFocus();

		await user.keyboard('{Escape}');
		expect(screen.queryByRole('alertdialog')).toBeNull();
		expect(service.calls).not.toContain('revoke');
		expect(screen.getAllByTestId('access-key')).toHaveLength(1);
	});
});
