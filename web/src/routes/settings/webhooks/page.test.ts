/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeWebhooksApi } from '$lib/models/webhooks/FakeWebhooksApi';
import { MANAGE_WEBHOOKS } from '$lib/models/webhooks/types';
import Page from './+page.svelte';

const world = vi.hoisted(() => ({ services: null as unknown }));
vi.mock('$lib/di', () => ({ services: () => world.services }));

function wire(permissions: string[]) {
	world.services = {
		webhooks: new FakeWebhooksApi(),
		drives: new FakeDriveApi(),
		accessKeys: { caller: async () => ({ subject: 'bob', tenantId: 't', roles: ['member'], scopes: [], permissions }) }
	};
}

describe('/settings/webhooks', () => {
	it('hides the create action without drive.webhooks.manage', async () => {
		wire([]);
		render(Page);

		expect(await screen.findByText('You have no webhooks.')).toBeInTheDocument();
		expect(screen.queryByRole('button', { name: 'New webhook' })).toBeNull();
	});

	it('offers the create action with drive.webhooks.manage', async () => {
		wire([MANAGE_WEBHOOKS]);
		render(Page);

		expect(await screen.findByRole('button', { name: 'New webhook' })).toBeInTheDocument();
	});
});
