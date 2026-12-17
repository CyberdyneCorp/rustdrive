/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeLegalHoldsApi } from '$lib/models/legalHolds/FakeLegalHoldsApi';
import { ADMIN_LEGAL_HOLD } from '$lib/models/legalHolds/types';
import { FakeRetentionApi } from '$lib/models/retention/FakeRetentionApi';
import Page from './+page.svelte';

const world = vi.hoisted(() => ({ services: null as unknown }));
vi.mock('$lib/di', () => ({ services: () => world.services }));

function wire(permissions: string[]) {
	const retention = new FakeRetentionApi();
	const legalHolds = new FakeLegalHoldsApi();
	const drives = new FakeDriveApi();
	const caller = vi.fn(async () => ({ subject: 'bob', tenantId: 't', roles: ['admin'], scopes: [], permissions }));
	world.services = { retention, legalHolds, drives, accessKeys: { caller } };
	return { caller, calls: () => [...retention.calls, ...legalHolds.calls, ...drives.calls] };
}

describe('/admin/retention', () => {
	it('requests no policy and no hold for an admin without the permissions', async () => {
		const { calls } = wire(['drive.admin.quotas']);
		render(Page);
		expect(await screen.findByRole('status', { name: 'Not authorized' })).toBeInTheDocument();
		expect(calls()).toEqual([]);
	});

	it('requests only holds for a caller who may only manage holds', async () => {
		const { caller, calls } = wire([ADMIN_LEGAL_HOLD]);
		render(Page);
		expect(await screen.findByText('No active holds.')).toBeInTheDocument();
		expect(calls()).toEqual(['holds:active']);
		expect(caller).toHaveBeenCalledOnce();
	});
});
