/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeSitesApi } from '$lib/models/sites/FakeSitesApi';
import { PUBLISH_SITE, type PublishSiteRequest } from '$lib/models/sites/types';
import { SitesListVM } from '$lib/viewmodels/sites/SitesListVM.svelte';
import { formatDate } from '../drive/driveFormat';
import SitesListView from './SitesListView.svelte';

async function publish(api: FakeSitesApi, folderId: string, request: PublishSiteRequest) {
	api.addFolder(folderId);
	const preview = await api.preview(folderId, request);
	return api.publish(folderId, request, preview.confirmationToken);
}

async function setup(permissions: string[] = [PUBLISH_SITE]) {
	const api = new FakeSitesApi();
	await publish(api, 'a', { target: 'rustdrive', slug: 'blog' });
	await publish(api, 'b', { target: 'arweave', slug: 'forever' });
	const vm = new SitesListVM({ api, permissions: async () => permissions });
	await vm.open();
	render(SitesListView, { vm });
	return { api };
}

function row(slug: string): HTMLElement {
	return screen.getAllByTestId('site').find((r) => within(r).queryByText(slug))!;
}

describe('SitesListView', () => {
	it('shows target, address, snapshot date and publisher of each site', async () => {
		await setup();

		const blog = row('blog');
		expect(within(blog).getByText('Rustdrive')).toBeInTheDocument();
		expect(within(blog).getByRole('link', { name: 'https://blog.sites.localhost' })).toHaveAttribute('rel', 'noopener noreferrer');
		expect(within(blog).getByText(formatDate('2026-12-06T10:00:00Z'))).toBeInTheDocument();
		expect(within(blog).getByText('ada')).toBeInTheDocument();
		expect(within(row('forever')).getByText('Arweave')).toBeInTheDocument();
	});

	it('unpublishes after a confirmation and drops the row', async () => {
		await setup();
		await userEvent.click(screen.getByRole('button', { name: 'Unpublish blog' }));
		const confirm = screen.getByRole('alertdialog', { name: 'Unpublish site' });
		expect(confirm).toHaveTextContent(/within 60 seconds/);

		await userEvent.click(within(confirm).getByRole('button', { name: 'Unpublish' }));
		expect(screen.queryByText('blog')).toBeNull();
		expect(screen.getByRole('status')).toHaveTextContent('blog was unpublished.');
	});

	it('states that an unpublished Arweave site stays on the network', async () => {
		await setup();
		await userEvent.click(screen.getByRole('button', { name: 'Unpublish forever' }));
		const confirm = screen.getByRole('alertdialog', { name: 'Unpublish site' });
		expect(confirm).toHaveTextContent(/stays permanently available on Arweave/);

		await userEvent.click(within(confirm).getByRole('button', { name: 'Unpublish' }));
		expect(screen.getByRole('status')).toHaveTextContent(/remains permanently available on Arweave/);
	});

	it('republishes through the publish dialog with the target kept', async () => {
		const { api } = await setup();
		await userEvent.click(screen.getByRole('button', { name: 'Republish blog' }));
		const dialog = screen.getByRole('dialog', { name: 'Publish blog' });
		expect(within(dialog).getByRole('radio', { name: 'Rustdrive' })).toBeDisabled();
		expect(within(dialog).getByLabelText('Slug')).toHaveValue('blog');

		await userEvent.click(within(dialog).getByRole('button', { name: 'Preview' }));
		await userEvent.click(await within(dialog).findByRole('button', { name: 'Publish' }));
		expect(api.publishCalls).toEqual(['a', 'b', 'a']);
		await userEvent.click(within(dialog).getByRole('button', { name: 'Done' }));
		expect(screen.queryByRole('dialog')).toBeNull();
	});

	it('hides republish and unpublish without drive.site.publish', async () => {
		await setup([]);
		expect(screen.getAllByTestId('site')).toHaveLength(2);
		expect(screen.queryByRole('button', { name: /Unpublish|Republish/ })).toBeNull();
	});

	it('offers Load more when the visible sites are gone but more pages remain', async () => {
		const api = new FakeSitesApi();
		for (let i = 0; i < 101; i += 1) await publish(api, `f${i}`, { target: 'rustdrive', slug: `site-${i}` });
		const vm = new SitesListVM({ api, permissions: async () => [] });
		await vm.open();
		vm.sites = [];
		render(SitesListView, { vm });

		expect(screen.queryByText(/No published sites/)).toBeNull();
		await userEvent.click(screen.getByRole('button', { name: 'Load more' }));
		expect(screen.getAllByTestId('site')).toHaveLength(1);
	});

	it('returns focus to the Unpublish button on cancel and to the notice after an unpublish', async () => {
		await setup();
		const opener = screen.getByRole('button', { name: 'Unpublish blog' });
		await userEvent.click(opener);
		await userEvent.keyboard('{Escape}');
		expect(screen.queryByRole('alertdialog')).toBeNull();
		expect(opener).toHaveFocus();

		await userEvent.click(opener);
		await userEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Unpublish' }));
		expect(screen.getByRole('status')).toHaveFocus();
	});
});
