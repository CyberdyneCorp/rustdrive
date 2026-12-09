import { describe, expect, it, vi } from 'vitest';
import { ApiError } from '$lib/models/problem';
import { FakeStorageApi } from '$lib/models/storage/FakeStorageApi';
import type { StorageApi } from '$lib/models/storage/StorageApi';
import type { ArweaveArchive } from '$lib/models/storage/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { ArchiveDialogVM } from './ArchiveDialogVM.svelte';

const unavailable = () => new ApiError({ status: 503, code: 'unavailable', title: 'Try again later.' });
const refused = () => new ApiError({ status: 409, code: 'confirmation_invalid', title: 'Expired.' });

function setup(storage?: Pick<StorageApi, 'estimate' | 'archive'>) {
	const api = new FakeStorageApi();
	api.addFile('f', 'write', 500);
	const archived: ArweaveArchive[] = [];
	const onRenewed = vi.fn();
	const vm = new ArchiveDialogVM({
		storage: storage ?? api,
		fileId: 'f',
		onArchived: (archive) => void archived.push(archive),
		onRenewed,
		timers: new FakeTimers()
	});
	return { api, vm, archived, onRenewed };
}

describe('ArchiveDialogVM', () => {
	it('shows the estimate and sends no archive request before the user confirms', async () => {
		const { api, vm } = setup();
		await vm.open();

		expect(vm.estimate).toMatchObject({ mode: 'full', size: 500, cost: '500', permanent: true });
		expect(vm.estimate?.notice).toMatch(/permanent/);
		expect(vm.canConfirm).toBe(true);
		expect(api.archiveCalls).toEqual([]);
	});

	it('re-estimates when the mode changes and archives with that estimate on confirm', async () => {
		const { api, vm, archived } = setup();
		await vm.open();
		await vm.setMode('anchor');
		expect(vm.estimate).toMatchObject({ mode: 'anchor', size: 160 });
		expect(api.archiveCalls).toEqual([]);

		await vm.confirm();

		expect(api.archiveCalls).toEqual([['f', 'anchor']]);
		expect(vm.archived?.state).toBe('pending');
		expect(archived).toHaveLength(1);
		expect(vm.canConfirm).toBe(false);
		await vm.confirm();
		expect(api.archiveCalls).toHaveLength(1);
	});

	it('shows the balance on a 402 and keeps confirm off', async () => {
		const { api, vm, archived } = setup();
		api.balance = 120n;
		await vm.open();

		await vm.confirm();

		expect(vm.shortfall).toEqual({ balance: '120', required: '500' });
		expect(vm.canConfirm).toBe(false);
		expect(archived).toEqual([]);
		expect(api.states.get('f')!.arweave).toEqual([]);
	});

	it('takes the balance and required amount from the 402 body', async () => {
		const { api } = setup();
		const storage: Pick<StorageApi, 'estimate' | 'archive'> = {
			estimate: (fileId, mode) => api.estimate(fileId, mode),
			archive: () => {
				const body = { balance: '7', required: '900' };
				throw new ApiError({ status: 402, code: 'insufficient_credits', title: 'Not enough credits.' }, undefined, body);
			}
		};
		const { vm } = setup(storage);
		await vm.open();
		await vm.confirm();
		expect(vm.shortfall).toEqual({ balance: '7', required: '900' });
	});

	it('fetches a fresh estimate when the token was refused', async () => {
		const { api } = setup();
		const archive = vi.fn<StorageApi['archive']>().mockRejectedValueOnce(refused());
		const { vm, onRenewed } = setup({ estimate: (fileId, mode) => api.estimate(fileId, mode), archive });
		await vm.open();
		const first = vm.estimate?.confirmationToken;

		await vm.confirm();

		expect(vm.renewed).toBe(true);
		expect(vm.estimate?.confirmationToken).not.toBe(first);
		expect(vm.archived).toBeNull();
		expect(vm.errors.error).toBeNull();
		expect(onRenewed).toHaveBeenCalledOnce();
	});

	it('shows the estimate a retry fetched after a transient failure', async () => {
		const { api } = setup();
		const estimate = vi.fn<StorageApi['estimate']>((fileId, mode) => api.estimate(fileId, mode));
		estimate.mockRejectedValueOnce(unavailable());
		const { vm } = setup({ estimate, archive: (...args) => api.archive(...args) });
		await vm.open();
		expect(vm.errors.canRetry).toBe(true);
		expect(vm.estimate).toBeNull();

		await vm.errors.retry();

		expect(vm.errors.error).toBeNull();
		expect(vm.estimate).toMatchObject({ mode: 'full', size: 500 });
		expect(vm.canConfirm).toBe(true);
	});

	it('renews the estimate when a retried archive finds its token used', async () => {
		const { api } = setup();
		const archive = vi.fn<StorageApi['archive']>().mockRejectedValueOnce(unavailable()).mockRejectedValueOnce(refused());
		const { vm, onRenewed } = setup({ estimate: (fileId, mode) => api.estimate(fileId, mode), archive });
		await vm.open();
		const first = vm.estimate?.confirmationToken;
		await vm.confirm();
		expect(vm.errors.canRetry).toBe(true);

		await vm.errors.retry();

		expect(archive).toHaveBeenCalledTimes(2);
		expect(vm.renewed).toBe(true);
		expect(vm.estimate?.confirmationToken).not.toBe(first);
		expect(vm.canConfirm).toBe(true);
		expect(onRenewed).toHaveBeenCalledOnce();
	});

	it('shows the shortfall a retried archive got', async () => {
		const { api } = setup();
		const archive = vi.fn<StorageApi['archive']>((...args) => api.archive(...args)).mockRejectedValueOnce(unavailable());
		const { vm } = setup({ estimate: (fileId, mode) => api.estimate(fileId, mode), archive });
		api.balance = 120n;
		await vm.open();
		await vm.confirm();

		await vm.errors.retry();

		expect(vm.shortfall).toEqual({ balance: '120', required: '500' });
		expect(vm.canConfirm).toBe(false);
	});

	it('keeps the mode while an archive request is in flight', async () => {
		const { api } = setup();
		let release = () => {};
		const slow = new Promise<void>((resolve) => (release = resolve));
		const estimate = vi.fn<StorageApi['estimate']>((fileId, mode) => api.estimate(fileId, mode));
		const archive = vi.fn<StorageApi['archive']>(async (...args) => {
			await slow;
			return api.archive(...args);
		});
		const { vm } = setup({ estimate, archive });
		await vm.open();
		const confirming = vm.confirm();
		expect(vm.confirming).toBe(true);

		await vm.setMode('anchor');
		release();
		await confirming;

		expect(vm.mode).toBe('full');
		expect(estimate).toHaveBeenCalledOnce();
		expect(vm.archived?.mode).toBe('full');
		expect(vm.confirming).toBe(false);
	});

	it('shows other failures and allows another try', async () => {
		const { api, vm } = setup();
		await vm.open();
		api.canArchive = false;
		await vm.confirm();
		expect(vm.errors.error?.code).toBe('forbidden');
		expect(vm.canConfirm).toBe(true);
	});

	it('keeps the estimate of the mode chosen last', async () => {
		const { api } = setup();
		let release = () => {};
		const slow = new Promise<void>((resolve) => (release = resolve));
		const estimate = vi.fn<StorageApi['estimate']>(async (fileId, mode) => {
			if (mode === 'full') await slow;
			return api.estimate(fileId, mode);
		});
		const { vm } = setup({ estimate, archive: (...args) => api.archive(...args) });
		const opening = vm.open();
		await vm.setMode('anchor');
		release();
		await opening;
		expect(vm.estimate?.mode).toBe('anchor');
	});
});
