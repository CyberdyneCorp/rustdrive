/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { ARWEAVE_UPLOAD } from '$lib/models/storage/types';
import { CID, completePin, pinFile, storageSetup } from '$lib/viewmodels/storage/storageTesting';
import StorageStatus from './StorageStatus.svelte';

describe('StorageStatus', () => {
	it('pins a file and shows its CID when ipfs.pinned arrives, without a reload', async () => {
		const { api, vm, feed, copied } = storageSetup();
		await vm.open('f');
		vm.follow(feed);
		render(StorageStatus, { vm });
		expect(screen.getByText('Not pinned.')).toBeTruthy();

		await userEvent.click(screen.getByRole('button', { name: 'Pin to IPFS' }));
		await vi.waitFor(() => expect(screen.getByTestId('pin').textContent).toContain('pinning'));
		expect(screen.queryByRole('button', { name: 'Pin to IPFS' })).toBeNull();

		completePin(api);
		feed.change('ipfs.pinned', 'f');

		await vi.waitFor(() => expect(screen.getByTestId('pin').textContent).toContain(CID));
		expect(screen.getByTestId('pin').textContent).toContain('pinned');
		expect(screen.getByRole('status').textContent).toBe('');
		await userEvent.click(screen.getByRole('button', { name: `Copy CID ${CID}` }));
		expect(copied).toEqual([CID]);
		expect(screen.getByRole('status').textContent).toBe('CID copied');
		expect(screen.getByRole('button', { name: 'Unpin' })).toBeTruthy();
	});

	it('shows an archive confirmed live from arweave.confirmed', async () => {
		const { api, vm, feed } = storageSetup();
		const estimate = await api.estimate('f', 'full');
		await api.archive('f', 'full', estimate.confirmationToken);
		await vm.open('f');
		vm.follow(feed);
		render(StorageStatus, { vm });
		expect(screen.getByTestId('archive').textContent).toContain('pending');

		Object.assign(api.states.get('f')!.arweave[0]!, { state: 'confirmed', itemId: 'item-1', bundleTx: 'tx-1' });
		feed.change('arweave.confirmed', 'f');

		await vi.waitFor(() => expect(screen.getByTestId('archive').textContent).toContain('confirmed'));
		expect(screen.getByTestId('archive').textContent).toContain('item-1');
		expect(screen.getByTestId('archive').textContent).toContain('tx-1');
	});

	it('hides pin, unpin and archive without their permissions', async () => {
		const { api, vm } = storageSetup([]);
		await pinFile(api);
		await vm.open('f');
		render(StorageStatus, { vm });
		expect(screen.getByTestId('pin').textContent).toContain('pinned');

		expect(screen.getByRole('heading', { name: 'IPFS' })).toBeTruthy();
		for (const name of ['Pin to IPFS', 'Unpin', 'Archive to Arweave…']) {
			expect(screen.queryByRole('button', { name })).toBeNull();
		}
	});

	it('archives through the cost dialog, sending nothing before the user confirms', async () => {
		const { api, vm } = storageSetup();
		await vm.open('f');
		render(StorageStatus, { vm });

		await userEvent.click(screen.getByRole('button', { name: 'Archive to Arweave…' }));
		const dialog = await screen.findByRole('dialog');
		const estimate = within(dialog).getByLabelText('Estimate');
		expect(estimate.textContent).toContain('Full');
		expect(estimate.textContent).toContain('500 B');
		expect(within(dialog).getByTestId('cost').textContent).toBe('0.0000000005 AR');
		expect(within(dialog).getByRole('note').textContent).toMatch(/permanent/);
		expect(api.archiveCalls).toEqual([]);

		await userEvent.click(within(dialog).getByRole('radio', { name: /Anchor only/ }));
		await vi.waitFor(() => expect(within(dialog).getByLabelText('Estimate').textContent).toContain('Anchor only'));
		expect(api.archiveCalls).toEqual([]);

		await userEvent.click(within(dialog).getByRole('button', { name: 'Archive permanently' }));

		await vi.waitFor(() => expect(within(dialog).getByRole('status').textContent).toContain('Archive requested'));
		expect(api.archiveCalls).toEqual([['f', 'anchor']]);
		await vi.waitFor(() => expect(screen.getByTestId('archive').textContent).toContain('anchor only'));
		await userEvent.click(within(dialog).getByRole('button', { name: 'Done' }));
		expect(screen.queryByRole('dialog')).toBeNull();
	});

	it('hides unpin from a pinned file without the pin permission', async () => {
		const { api, vm } = storageSetup([ARWEAVE_UPLOAD]);
		await pinFile(api);
		await vm.open('f');
		render(StorageStatus, { vm });
		expect(screen.queryByRole('button', { name: 'Unpin' })).toBeNull();
		expect(screen.getByRole('button', { name: 'Archive to Arweave…' })).toBeTruthy();
	});

	it('keeps the mode radios fixed while the archive request is in flight', async () => {
		const { api, vm } = storageSetup();
		let release = () => {};
		const slow = new Promise<void>((resolve) => (release = resolve));
		const archive = api.archive.bind(api);
		vi.spyOn(api, 'archive').mockImplementation(async (...args) => {
			await slow;
			return archive(...args);
		});
		await vm.open('f');
		render(StorageStatus, { vm });
		await userEvent.click(screen.getByRole('button', { name: 'Archive to Arweave…' }));
		const dialog = await screen.findByRole('dialog');
		await vi.waitFor(() => expect(within(dialog).getByTestId('cost')).toBeTruthy());

		await userEvent.click(within(dialog).getByRole('button', { name: 'Archive permanently' }));

		const anchor = within(dialog).getByRole('radio', { name: /Anchor only/ }) as HTMLInputElement;
		expect(anchor.disabled).toBe(true);
		release();
		await vi.waitFor(() => expect(within(dialog).getByRole('status').textContent).toContain('Archive requested'));
	});

	it('shows the balance when the credits are short (402)', async () => {
		const { api, vm } = storageSetup();
		api.balance = 120n;
		await vm.open('f');
		render(StorageStatus, { vm });

		await userEvent.click(screen.getByRole('button', { name: 'Archive to Arweave…' }));
		const dialog = await screen.findByRole('dialog');
		await vi.waitFor(() => expect(within(dialog).getByTestId('cost')).toBeTruthy());
		await userEvent.click(within(dialog).getByRole('button', { name: 'Archive permanently' }));

		const alert = await within(dialog).findByRole('alert');
		expect(alert.textContent).toContain('0.00000000012 AR');
		expect(alert.textContent).toContain('0.0000000005 AR');
		expect((within(dialog).getByRole('button', { name: 'Archive permanently' }) as HTMLButtonElement).disabled).toBe(true);
	});

	it('says a file it cannot read is not available', async () => {
		const { vm } = storageSetup();
		await vm.open('missing');
		const onClose = vi.fn();
		render(StorageStatus, { vm, onClose });
		expect(screen.getByText('This file is not available.')).toBeTruthy();
		await userEvent.click(screen.getByRole('button', { name: 'Close' }));
		expect(onClose).toHaveBeenCalledOnce();
	});
});
