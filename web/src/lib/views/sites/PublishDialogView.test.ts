/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { FakeSitesApi } from '$lib/models/sites/FakeSitesApi';
import { PublishDialogVM } from '$lib/viewmodels/sites/PublishDialogVM.svelte';
import PublishDialogView from './PublishDialogView.svelte';

function setup() {
	const api = new FakeSitesApi();
	api.addFolder('f', 'manage', 12, 4096, 2);
	const onClose = vi.fn();
	const vm = new PublishDialogVM({ api, folderId: 'f' });
	render(PublishDialogView, { vm, folderName: 'Handbook', onClose });
	return { api, onClose };
}

describe('PublishDialogView', () => {
	it('shows the server preview before any publish request', async () => {
		const { api } = setup();
		const dialog = screen.getByRole('dialog', { name: 'Publish Handbook' });
		expect(within(dialog).queryByRole('button', { name: 'Publish' })).toBeNull();

		await userEvent.type(screen.getByLabelText('Slug'), 'handbook');
		await userEvent.click(screen.getByRole('button', { name: 'Preview' }));

		const preview = await screen.findByRole('region', { name: 'Preview' });
		expect(within(preview).getByTestId('preview-files')).toHaveTextContent('12 (4.0 KB)');
		expect(within(preview).getByTestId('preview-skipped')).toHaveTextContent(/^2 /);
		expect(within(preview).getByRole('link', { name: 'https://handbook.sites.localhost' })).toBeInTheDocument();
		expect(within(preview).getByText('The files become public in plaintext.')).toBeInTheDocument();
		expect(api.publishCalls).toEqual([]);

		await userEvent.click(within(preview).getByRole('button', { name: 'Publish' }));
		expect(api.publishCalls).toEqual(['f']);
		expect(await screen.findByRole('status')).toHaveTextContent('handbook is published.');
	});

	it('keeps the Arweave confirmation disabled until the slug is typed', async () => {
		const { api } = setup();
		await userEvent.click(screen.getByRole('radio', { name: 'Arweave' }));
		await userEvent.type(screen.getByLabelText('Slug'), 'forever');
		await userEvent.click(screen.getByRole('button', { name: 'Preview' }));

		const preview = await screen.findByRole('region', { name: 'Preview' });
		expect(within(preview).getByTestId('preview-cost')).toHaveTextContent(/AR/);
		expect(within(preview).getByText(/cannot be undone/)).toBeInTheDocument();
		const confirm = within(preview).getByRole('button', { name: 'Publish permanently' });
		expect(confirm).toBeDisabled();

		await userEvent.type(within(preview).getByLabelText(/to confirm/), 'forevr');
		expect(confirm).toBeDisabled();
		await userEvent.clear(within(preview).getByLabelText(/to confirm/));
		await userEvent.type(within(preview).getByLabelText(/to confirm/), 'forever');
		expect(confirm).toBeEnabled();
		await userEvent.click(confirm);
		expect(api.publishCalls).toEqual(['f']);
		expect(await screen.findByRole('status')).toHaveTextContent(/Building forever/);
	});

	it('offers a custom domain for the IPFS target only', async () => {
		setup();
		expect(screen.queryByLabelText(/Custom domain/)).toBeNull();
		await userEvent.click(screen.getByRole('radio', { name: 'IPFS' }));
		expect(screen.getByLabelText(/Custom domain/)).toBeInTheDocument();
		await userEvent.click(screen.getByRole('radio', { name: 'Arweave' }));
		expect(screen.queryByLabelText(/Custom domain/)).toBeNull();
	});

	it('hides the preview once a field changes', async () => {
		setup();
		await userEvent.type(screen.getByLabelText('Slug'), 'handbook');
		await userEvent.click(screen.getByRole('button', { name: 'Preview' }));
		expect(await screen.findByRole('region', { name: 'Preview' })).toBeInTheDocument();

		await userEvent.click(screen.getByRole('checkbox', { name: /single-page app/ }));
		expect(screen.queryByRole('region', { name: 'Preview' })).toBeNull();
	});

	it('explains an invalid slug without calling the server', async () => {
		setup();
		await userEvent.type(screen.getByLabelText('Slug'), 'ab');
		await userEvent.click(screen.getByRole('button', { name: 'Preview' }));
		expect(screen.getByRole('alert')).toHaveTextContent(/3 to 63/);
	});

	it('keeps the form disabled while the live site is looked up', async () => {
		const api = new FakeSitesApi();
		api.addFolder('f');
		const vm = new PublishDialogVM({ api, folderId: 'f' });
		vm.loading = true;
		render(PublishDialogView, { vm, folderName: 'Handbook', onClose: vi.fn() });

		expect(screen.getByLabelText('Slug')).toBeDisabled();
		expect(screen.getByRole('radio', { name: 'IPFS' })).toBeDisabled();
		expect(screen.getByRole('button', { name: 'Preview' })).toBeDisabled();
	});
});
