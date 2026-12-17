/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import type { Drive } from '$lib/models/drive/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { DriveTrashVM } from '$lib/viewmodels/drive/DriveTrashVM.svelte';
import DriveTrashView from './DriveTrashView.svelte';

async function setup(access: Drive['access']) {
	const api = new FakeDriveApi();
	const drive = api.addDrive('Team', access, 'shared');
	await api.trashFile(api.addFile(drive.rootId, 'old.txt').id);
	const vm = new DriveTrashVM(api, new FakeTimers());
	await vm.open(drive.id);
	render(DriveTrashView, { vm });
	return { api, vm };
}

describe('DriveTrashView', () => {
	it('offers permanent delete and empty trash to managers, after a confirmation', async () => {
		const { vm } = await setup('manage');

		expect(screen.getByRole('button', { name: 'Delete forever' })).toBeDisabled();
		await userEvent.click(screen.getByRole('button', { name: 'Empty trash…' }));
		expect(screen.getByText('Delete everything in the trash for good?')).toBeInTheDocument();
		await userEvent.click(screen.getByRole('button', { name: 'Empty trash' }));

		await vi.waitFor(() => expect(screen.getByText('The trash is empty.')).toBeInTheDocument());
		expect(vm.items).toEqual([]);
	});

	it('says how many items the retention rules kept, and nothing about holds', async () => {
		const { api, vm } = await setup('manage');
		api.retained.add(vm.items[0]!.id);
		await userEvent.click(screen.getByRole('button', { name: 'Empty trash…' }));
		await userEvent.click(screen.getByRole('button', { name: 'Empty trash' }));

		const kept = await screen.findByRole('status');
		expect(kept).toHaveTextContent("1 item was not deleted, because your organization's retention rules keep it.");
		expect(document.body.textContent).not.toMatch(/hold|legal/i);
		await userEvent.click(screen.getByRole('button', { name: 'Dismiss' }));
		expect(screen.queryByTestId('trash-kept')).toBeNull();

		await userEvent.click(screen.getByRole('checkbox'));
		await userEvent.click(screen.getByRole('button', { name: 'Delete forever' }));
		expect(await screen.findByRole('alert')).toHaveTextContent(
			"old.txt: This content is kept by your organization's retention rules. It was not deleted."
		);
		expect(document.body.textContent).not.toMatch(/hold|legal/i);
	});

	it('offers only restore to other members', async () => {
		const { api } = await setup('write');

		expect(screen.queryByRole('button', { name: 'Delete forever' })).toBeNull();
		expect(screen.queryByRole('button', { name: /Empty trash/ })).toBeNull();
		await userEvent.click(screen.getByRole('checkbox'));
		await userEvent.click(screen.getByRole('button', { name: 'Restore' }));

		await vi.waitFor(() => expect(screen.getByText('The trash is empty.')).toBeInTheDocument());
		expect(api.calls).toContainEqual(expect.stringMatching(/^restoreFile:/));
	});
});
