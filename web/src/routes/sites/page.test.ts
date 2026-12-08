/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import { FakeSitesApi } from '$lib/models/sites/FakeSitesApi';
import { PUBLISH_SITE } from '$lib/models/sites/types';
import Page from './+page.svelte';

const world = vi.hoisted(() => ({ services: null as unknown }));
vi.mock('$lib/di', () => ({ services: () => world.services }));

async function wire(permissions: string[]) {
	const sites = new FakeSitesApi();
	sites.addFolder('f');
	const preview = await sites.preview('f', { target: 'rustdrive', slug: 'blog' });
	await sites.publish('f', { target: 'rustdrive', slug: 'blog' }, preview.confirmationToken);
	world.services = {
		sites,
		accessKeys: { caller: async () => ({ subject: 'ada', tenantId: 't', roles: ['member'], scopes: [], permissions }) }
	};
}

describe('/sites', () => {
	it('lists the caller sites with their actions for holders of drive.site.publish', async () => {
		await wire([PUBLISH_SITE]);
		render(Page);

		expect(await screen.findByRole('button', { name: 'Unpublish blog' })).toBeInTheDocument();
		expect(screen.getByRole('button', { name: 'Republish blog' })).toBeInTheDocument();
	});

	it('shows the list without actions to others', async () => {
		await wire([]);
		render(Page);

		expect(await screen.findByText('blog')).toBeInTheDocument();
		expect(screen.queryByRole('button', { name: 'Unpublish blog' })).toBeNull();
	});
});
