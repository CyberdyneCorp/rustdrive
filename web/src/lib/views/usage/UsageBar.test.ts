/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeUsageApi } from '$lib/models/usage/FakeUsageApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { UsageVM } from '$lib/viewmodels/usage/UsageVM.svelte';
import UsageBanner from './UsageBanner.svelte';
import UsageBar from './UsageBar.svelte';

const GIB = 1024 ** 3;

async function usageWith(change: (api: FakeUsageApi) => void): Promise<UsageVM> {
	const api = new FakeUsageApi();
	change(api);
	const vm = new UsageVM({ api, timers: new FakeTimers() });
	await vm.refresh();
	return vm;
}

describe('UsageBar', () => {
	it('has its own name, apart from the file storage panel', async () => {
		render(UsageBar, { usage: await usageWith(() => {}) });
		expect(screen.getByRole('region', { name: 'Storage usage' })).toBeInTheDocument();
	});

	it('shows the caller against their cap and the organization against its limit, styled by level', async () => {
		const usage = await usageWith((api) => {
			api.current.tenant = { usedBytes: 96 * GIB, pendingBytes: 0, limitBytes: 100 * GIB, level: 95, plan: 'pro' };
			api.current.caller = { usedBytes: 4 * GIB, pendingBytes: 0, capBytes: 10 * GIB, level: 0 };
		});
		render(UsageBar, { usage });

		const [caller, tenant] = screen.getAllByTestId('usage-figure');
		expect(caller!.textContent).toContain('Your cap');
		expect(caller!.textContent).toContain('4.0 GB of 10.0 GB');
		expect(caller!.dataset.band).toBe('0');
		expect(tenant!.textContent).toContain('96.0 GB of 100.0 GB');
		expect(tenant!.dataset.band).toBe('95');
		expect(screen.getByRole('meter', { name: 'Organization: 96 % used' })).toHaveClass('band-95');
	});

	it('shows the used size without a percentage when the organization has no limit', async () => {
		const usage = await usageWith((api) => {
			api.current.tenant = { usedBytes: 5 * GIB, pendingBytes: 0, limitBytes: null, level: 0, plan: null };
		});
		render(UsageBar, { usage });

		expect(screen.getByTestId('usage-figure').textContent).toContain('5.0 GB used');
		expect(screen.queryByRole('meter')).toBeNull();
	});
});

describe('UsageBanner', () => {
	it('warns with the scope and free space and can be dismissed below 100 %', async () => {
		const usage = await usageWith((api) => {
			api.current.caller = { usedBytes: 8.5 * GIB, pendingBytes: 0, capBytes: 10 * GIB, level: 80 };
		});
		render(UsageBanner, { usage });

		expect(screen.getByRole('alert').textContent).toContain('Your storage cap is at 80 % or more: 1.5 GB free.');
		await userEvent.click(screen.getByRole('button', { name: 'Dismiss storage warning' }));
		expect(screen.queryByRole('alert')).toBeNull();
	});

	it('cannot be dismissed at 100 % and says uploads are refused while deletes work', async () => {
		const usage = await usageWith((api) => {
			api.current.tenant = { usedBytes: 100 * GIB, pendingBytes: 0, limitBytes: 100 * GIB, level: 100, plan: 'pro' };
		});
		render(UsageBanner, { usage });

		expect(screen.getByRole('alert').textContent).toContain(
			"The organization's storage is full. New uploads are refused; deleting files still works."
		);
		expect(screen.queryByRole('button', { name: 'Dismiss storage warning' })).toBeNull();
	});
});
