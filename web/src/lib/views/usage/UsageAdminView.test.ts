/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeUsageApi } from '$lib/models/usage/FakeUsageApi';
import { ADMIN_QUOTAS } from '$lib/models/usage/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { UsageAdminVM } from '$lib/viewmodels/usage/UsageAdminVM.svelte';
import UsageAdminView from './UsageAdminView.svelte';

describe('UsageAdminView', () => {
	it('sets a 20 GB cap from the table, clears it, and queues a plan refresh', async () => {
		const api = new FakeUsageApi();
		api.userRows.push({ subject: 'u', usedBytes: 1024, pendingBytes: 0, capBytes: null, level: 0 });
		const vm = new UsageAdminVM({ api, permissions: async () => [ADMIN_QUOTAS], timers: new FakeTimers() });
		await vm.open();
		render(UsageAdminView, { vm });

		await userEvent.click(screen.getByRole('button', { name: 'Set the cap of u' }));
		await userEvent.type(screen.getByLabelText('Cap of u in GB'), '20');
		await userEvent.click(screen.getByRole('button', { name: 'Save' }));
		const row = screen.getByTestId('usage-user');
		expect(within(row).getByTestId('usage-cap').textContent).toContain('20.0 GB');

		await userEvent.click(within(row).getByRole('button', { name: 'Clear the cap of u' }));
		expect(within(row).getByTestId('usage-cap').textContent).toContain('No cap');

		await userEvent.click(screen.getByRole('button', { name: 'Refresh plan' }));
		expect(api.refreshes).toBe(1);
		expect(screen.getByText(/Plan sync queued/)).toBeInTheDocument();
	});
});
