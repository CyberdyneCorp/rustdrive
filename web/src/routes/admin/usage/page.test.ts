/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import { FakeUsageApi } from '$lib/models/usage/FakeUsageApi';
import { ADMIN_QUOTAS } from '$lib/models/usage/types';
import Page from './+page.svelte';

const world = vi.hoisted(() => ({ services: null as unknown }));
vi.mock('$lib/di', () => ({ services: () => world.services }));

/** Wires the route over a usage API that records every call it gets. */
function wire(permissions: string[]) {
	const calls: string[] = [];
	const api = new FakeUsageApi();
	api.userRows.push({ subject: 'alice', usedBytes: 4 * 1024 ** 3, pendingBytes: 0, capBytes: 20 * 1024 ** 3, level: 0 });
	const usage = new Proxy(api, {
		get(target, property, receiver) {
			const value = Reflect.get(target, property, receiver);
			if (typeof value !== 'function') return value;
			return (...args: unknown[]) => {
				calls.push(String(property));
				return value.apply(target, args);
			};
		}
	});
	world.services = {
		usage,
		accessKeys: { caller: async () => ({ subject: 'bob', tenantId: 't', roles: ['member'], scopes: [], permissions }) }
	};
	return { calls };
}

describe('/admin/usage', () => {
	it('shows the not-authorized page and requests no admin endpoint without drive.admin.quotas', async () => {
		const { calls } = wire(['drive.webhooks.manage']);
		render(Page);

		expect(await screen.findByRole('status', { name: 'Not authorized' })).toBeInTheDocument();
		expect(calls).toEqual([]);
	});

	it('loads the plan, the chart and the users for an admin', async () => {
		const { calls } = wire([ADMIN_QUOTAS]);
		render(Page);

		expect(await screen.findByText('Set by the operator')).toBeInTheDocument();
		expect(screen.getByTestId('usage-cap').textContent).toContain('20.0 GB');
		expect(calls.sort()).toEqual(['adminUsage', 'snapshots', 'users']);
	});
});
