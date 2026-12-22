import { describe, expect, it } from 'vitest';
import { FakeAiAdminApi } from '$lib/models/ai/FakeAiAdminApi';
import { ADMIN_AI } from '$lib/models/ai/types';
import { ApiError } from '$lib/models/problem';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { AiAdminVM } from './AiAdminVM.svelte';

async function opened(change: (api: FakeAiAdminApi) => void | Promise<unknown> = () => undefined, permissions = [ADMIN_AI]) {
	const api = new FakeAiAdminApi();
	await change(api);
	api.calls.length = 0;
	const vm = new AiAdminVM({ api, permissions: async () => permissions, timers: new FakeTimers() });
	await vm.open();
	return { api, vm };
}

const consented = (api: FakeAiAdminApi) => api.consent(api.provider!);

describe('AiAdminVM', () => {
	it('requests nothing without drive.admin.ai', async () => {
		const { api, vm } = await opened(undefined, ['drive.admin.quotas']);
		expect([vm.authorized, vm.overview, api.calls]).toEqual([false, null, []]);
	});

	it('consents with the provider and the notice hash that were shown', async () => {
		const { api, vm } = await opened();
		expect([vm.canConsent, vm.canWithdraw]).toEqual([true, false]);
		await vm.consent();
		expect(api.consents).toEqual([{ id: 'example', noticeSha256: 'a'.repeat(64) }]);
		expect([vm.overview?.state, vm.canConsent, vm.canWithdraw]).toEqual(['in_force', false, true]);
	});

	it('allows nothing when the notice changed meanwhile: it shows the new one and asks again', async () => {
		const { api, vm } = await opened();
		api.changeNotice('Now run by somebody else.', 'b'.repeat(64));
		await vm.consent();
		expect([vm.noticeChanged, vm.overview?.state, vm.notice, vm.errors.error]).toEqual([true, 'none', null, null]);
		expect(vm.overview?.provider?.notice).toBe('Now run by somebody else.');
		expect(api.calls).toEqual(['status', 'consent', 'status']);

		await vm.consent();
		expect(api.consents.map((c) => c.noticeSha256[0])).toEqual(['a', 'b']);
		expect([vm.noticeChanged, vm.overview?.state]).toEqual([false, 'in_force']);
	});

	it('offers a lapsed consent again', async () => {
		const { vm } = await opened(async (api) => {
			await consented(api);
			api.changeNotice('New.', 'b'.repeat(64));
		});
		expect([vm.overview?.state, vm.canConsent, vm.canWithdraw]).toEqual(['lapsed', true, true]);
	});

	it('withdraws only after a confirmation', async () => {
		const { api, vm } = await opened(consented);
		await vm.withdraw();
		vm.askWithdraw();
		vm.cancelWithdraw();
		await vm.withdraw();
		expect(api.calls).toEqual(['status']);
		vm.askWithdraw();
		await vm.withdraw();
		expect(api.calls).toEqual(['status', 'withdraw']);
		expect([vm.withdrawing, vm.overview?.state, vm.canWithdraw]).toEqual([false, 'withdrawn', false]);
		expect(vm.notice).toMatch(/Consent withdrawn/);
	});

	it('withdraws an earlier consent while the operator has the feature off', async () => {
		const { vm } = await opened(async (api) => {
			await consented(api);
			api.provider = null;
		});
		expect([vm.off, vm.canConsent, vm.canWithdraw]).toEqual([true, false, true]);
		vm.askWithdraw();
		await vm.withdraw();
		expect([vm.off, vm.canWithdraw, vm.notice]).toEqual([true, false, expect.stringMatching(/Consent withdrawn/)]);
	});

	it('says so when there was no consent to withdraw', async () => {
		const { vm } = await opened((api) => void (api.provider = null));
		vm.askWithdraw();
		await vm.withdraw();
		expect(vm.notice).toBe('There was no consent to withdraw.');
	});

	it('keeps the state when a change fails, and retries it', async () => {
		const { api, vm } = await opened();
		api.failNext = new ApiError({ status: 503, title: 'Service Unavailable' });
		await vm.consent();
		expect([vm.overview?.state, vm.errors.canRetry]).toEqual(['none', true]);
		await vm.errors.retry();
		expect(vm.overview?.state).toBe('in_force');
	});
});
