/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeHooksApi } from '$lib/models/hooks/FakeHooksApi';
import { ADMIN_HOOKS } from '$lib/models/hooks/types';
import Page from './+page.svelte';

const world = vi.hoisted(() => ({ services: null as unknown }));
vi.mock('$lib/di', () => ({ services: () => world.services }));

/** Wires the route over a hooks API that records every call it gets. */
function wire(permissions: string[]) {
	const calls: string[] = [];
	const hooks = new Proxy(new FakeHooksApi(), {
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
		hooks,
		drives: new FakeDriveApi(),
		accessKeys: { caller: async () => ({ subject: 'bob', tenantId: 't', roles: ['member'], scopes: [], permissions }) }
	};
	return { calls };
}

describe('/admin/hooks', () => {
	it('shows the not-authorized page and makes no hook call without drive.admin.hooks', async () => {
		const { calls } = wire(['drive.webhooks.manage']);
		render(Page);

		expect(await screen.findByRole('status', { name: 'Not authorized' })).toBeInTheDocument();
		expect(calls).toEqual([]);
	});

	it('loads components and bindings for an admin', async () => {
		const { calls } = wire([ADMIN_HOOKS]);
		render(Page);

		expect(await screen.findByText('No components uploaded yet.')).toBeInTheDocument();
		expect(calls.sort()).toEqual(['bindings', 'components']);
	});
});
