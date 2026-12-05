/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeLinksApi } from '$lib/models/sharing/FakeLinksApi';
import { FakeSharingApi } from '$lib/models/sharing/FakeSharingApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { LinkManagerVM } from '$lib/viewmodels/links/LinkManagerVM.svelte';
import { ShareDialogVM } from '$lib/viewmodels/share/ShareDialogVM.svelte';
import ShareDialog from './ShareDialog.svelte';

async function setup(me = 'ada') {
	const files = new FakeDriveApi();
	const drive = files.addDrive('My Drive', 'read');
	const folder = files.addFolder(drive.rootId, 'Projects');
	const file = files.addFile(folder.id, 'plan.txt');
	const sharing = new FakeSharingApi();
	sharing.addGrant(file.id, { type: 'user', id: 'ada' }, 'owner');
	sharing.addGrant(file.id, { type: 'group', id: 'team' }, 'editor', folder.id);
	const links = new FakeLinksApi();
	const copied: string[] = [];
	const vm = new ShareDialogVM({ sharing, files, me, timers: new FakeTimers() });
	const linkVm = new LinkManagerVM({
		links,
		clipboard: { writeText: async (text) => void copied.push(text) },
		origin: 'https://drive.example',
		timers: new FakeTimers()
	});
	await vm.open(file.id);
	await linkVm.open(file.id);

	const opener = document.createElement('button');
	opener.textContent = 'Share plan.txt';
	document.body.append(opener);
	opener.focus();
	const onClose = vi.fn();
	const view = render(ShareDialog, { vm, links: linkVm, onClose });
	return { vm, linkVm, sharing, copied, onClose, opener, view };
}

describe('ShareDialog', () => {
	it('is a labelled modal dialog that takes focus, closes on Escape and gives focus back', async () => {
		const { onClose, opener, view } = await setup();

		const dialog = screen.getByRole('dialog', { name: 'Share “plan.txt”' });
		expect(dialog).toHaveAttribute('aria-modal', 'true');
		expect(dialog.contains(document.activeElement)).toBe(true);

		await userEvent.keyboard('{Escape}');
		expect(onClose).toHaveBeenCalledOnce();

		view.unmount();
		expect(opener).toHaveFocus();
	});

	it('keeps Tab inside the dialog', async () => {
		await setup();
		const dialog = screen.getByRole('dialog');
		const close = within(dialog).getByRole('button', { name: 'Close' });
		close.focus();

		await userEvent.tab({ shift: true });

		expect(dialog.contains(document.activeElement)).toBe(true);
	});

	it('lists direct and inherited grants, and adds a collaborator without a reload', async () => {
		await setup();
		const grants = () => screen.getAllByTestId('grant').map((row) => row.textContent?.replace(/\s+/g, ' ').trim());
		expect(grants()[1]).toContain('inherited from Projects');

		await userEvent.type(screen.getByLabelText('User ID'), 'grace');
		await userEvent.selectOptions(within(screen.getByRole('form', { name: 'Share with' })).getByLabelText('Role'), 'editor');
		await userEvent.click(screen.getByRole('button', { name: 'Share' }));

		await vi.waitFor(() => expect(grants()[0]).toContain('User grace'));
		expect(screen.getByLabelText('Role of User grace')).toHaveValue('editor');
		expect(screen.getByLabelText('User ID')).toHaveValue('');
	});

	it('offers only the roles a subject type can hold', async () => {
		await setup();
		const form = within(screen.getByRole('form', { name: 'Share with' }));

		await userEvent.selectOptions(form.getByLabelText('Share with'), 'org');

		const roles = within(form.getByLabelText('Role')).getAllByRole('option').map((o) => o.textContent);
		expect(roles).toEqual(['Viewer']);
		expect(form.getByLabelText('Organization ID')).toBeInTheDocument();
	});

	it('shows why the last owner cannot be removed and keeps the grant', async () => {
		await setup();

		await userEvent.click(screen.getByRole('button', { name: 'Remove User ada' }));

		const alert = await screen.findByRole('alert');
		expect(alert).toHaveTextContent('Transfer ownership before you remove the last owner.');
		expect(screen.getAllByTestId('grant')[0]).toHaveTextContent('User ada');

		await userEvent.selectOptions(screen.getByLabelText('Role of User ada'), 'viewer');
		await vi.waitFor(() => expect(screen.getByLabelText('Role of User ada')).toHaveValue('owner'));

		await userEvent.click(within(screen.getByRole('alert')).getByRole('button', { name: 'Dismiss' }));
		expect(screen.queryByRole('alert')).toBeNull();
	});

	it('creates a link and shows its URL once', async () => {
		const { copied, linkVm } = await setup();
		const form = within(screen.getByRole('form', { name: 'Create a link' }));

		await userEvent.type(form.getByLabelText('Expires after (days)'), '7');
		await userEvent.click(form.getByRole('button', { name: 'Create link' }));

		const url = await screen.findByLabelText('New link');
		expect(url).toHaveValue('https://drive.example/s/token-1');
		await userEvent.click(screen.getByRole('button', { name: 'Copy link' }));
		expect(copied).toEqual(['https://drive.example/s/token-1']);
		expect(await screen.findByText('Copied.')).toBeInTheDocument();
		expect(screen.getAllByTestId('link')[0]).toHaveTextContent('expires');

		await userEvent.click(screen.getByRole('button', { name: 'Done' }));
		expect(screen.queryByLabelText('New link')).toBeNull();
		expect(linkVm.createdUrl).toBeNull();
		expect(document.body).not.toHaveTextContent('token-1');
	});

	it('is read-only for someone who does not manage the item', async () => {
		await setup('grace');

		expect(screen.getAllByTestId('grant')).toHaveLength(2);
		expect(screen.queryByRole('form', { name: 'Share with' })).toBeNull();
		expect(screen.queryByRole('button', { name: /Remove/ })).toBeNull();
		expect(screen.queryByRole('form', { name: 'Create a link' })).toBeNull();
		expect(screen.getByText('Only people who manage this item can change who has access.')).toBeInTheDocument();
	});
});
