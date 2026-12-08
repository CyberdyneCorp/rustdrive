/** @vitest-environment jsdom */
import { render, screen, waitFor } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import { FakeSitesApi } from '$lib/models/sites/FakeSitesApi';
import PublishDialog from './PublishDialog.svelte';

const world = vi.hoisted(() => ({ services: null as unknown }));
vi.mock('$lib/di', () => ({ services: () => world.services }));

describe('PublishDialog', () => {
	it('republishes a folder that already has a live site', async () => {
		const sites = new FakeSitesApi();
		sites.addFolder('f');
		const request = { target: 'ipfs' as const, slug: 'docs' };
		const preview = await sites.preview('f', request);
		await sites.publish('f', request, preview.confirmationToken);
		world.services = { sites };
		render(PublishDialog, { folderId: 'f', folderName: 'Docs', onClose: () => undefined });

		expect(await screen.findByDisplayValue('docs')).toBeInTheDocument();
		expect(screen.getByRole('radio', { name: 'IPFS' })).toBeChecked();
		expect(screen.getByRole('radio', { name: 'Rustdrive' })).toBeDisabled();
	});

	it('starts a new site for a folder without one, once the lookup answered', async () => {
		const sites = new FakeSitesApi();
		sites.addFolder('f');
		world.services = { sites };
		render(PublishDialog, { folderId: 'f', folderName: 'Docs', onClose: () => undefined });

		expect(screen.getByRole('dialog', { name: 'Publish Docs' })).toBeInTheDocument();
		expect(screen.getByRole('radio', { name: 'Rustdrive' })).toBeChecked();
		await waitFor(() => expect(screen.getByRole('radio', { name: 'IPFS' })).toBeEnabled());
		expect(screen.getByLabelText('Slug')).toBeEnabled();
	});
});
