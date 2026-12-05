/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import type { Drive } from '$lib/models/drive/types';
import { FakeMetadataApi } from '$lib/models/metadata/FakeMetadataApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { MetadataPanelVM } from '$lib/viewmodels/metadata/MetadataPanelVM.svelte';
import MetadataPanel from './MetadataPanel.svelte';

const CONTRACT = {
	type: 'object',
	required: ['status'],
	properties: { status: { enum: ['draft', 'signed'], title: 'Status' }, party: { type: 'string', title: 'Party' } }
};

async function setup(access: Drive['access']) {
	const api = new FakeMetadataApi();
	api.addFile('f');
	await api.registerSchema('legal.contract', CONTRACT);
	api.seed('f', 'legal.contract', { status: 'draft', party: 'Acme' });
	const drives = { getDrive: async (id: string) => ({ id, access }) as Drive };
	const vm = new MetadataPanelVM({ metadata: api, drives, timers: new FakeTimers() });
	await vm.open('f', 'd');
	await vm.select('legal.contract');
	render(MetadataPanel, { vm });
	return { api, vm };
}

describe('MetadataPanel', () => {
	it('edits an enum through a select, and saves', async () => {
		const { api } = await setup('write');
		const status = screen.getByLabelText('Status *') as HTMLSelectElement;

		expect([...status.options].map((o) => o.textContent)).toEqual(['Choose…', 'draft', 'signed']);
		const save = screen.getByRole('button', { name: 'Save' });
		expect(save).toBeDisabled();

		await userEvent.selectOptions(status, 'signed');
		expect(save).toBeEnabled();
		await userEvent.click(save);

		await expect.poll(async () => (await api.getDocument('f', 'legal.contract')).doc.status).toBe('signed');
	});

	it('shows the required error and disables saving when a required field is cleared', async () => {
		await setup('write');

		await userEvent.selectOptions(screen.getByLabelText('Status *'), '');

		expect(screen.getByText('Required.')).toBeInTheDocument();
		expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
	});

	it('offers to reload after a 412, keeping the input', async () => {
		const { api } = await setup('write');
		const party = screen.getByLabelText('Party') as HTMLInputElement;
		await userEvent.clear(party);
		await userEvent.type(party, 'Mine');
		await api.putDocument('f', 'legal.contract', { status: 'signed', party: 'Theirs' });

		await userEvent.click(screen.getByRole('button', { name: 'Save' }));

		expect(await screen.findByRole('alert')).toHaveTextContent('Your edits are kept');
		expect(party.value).toBe('Mine');
		await userEvent.click(screen.getByRole('button', { name: 'Reload latest' }));
		await expect.poll(() => (screen.getByLabelText('Party') as HTMLInputElement).value).toBe('Theirs');
	});

	it('is read-only for a viewer: disabled fields, no save, no add', async () => {
		await setup('read');

		expect(screen.getByLabelText('Status *')).toBeDisabled();
		expect(screen.getByLabelText('Party')).toBeDisabled();
		expect(screen.queryByRole('button', { name: 'Save' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Delete' })).toBeNull();
		expect(screen.queryByLabelText('New namespace')).toBeNull();
		expect(screen.getByText('You can view this metadata but not change it.')).toBeInTheDocument();
	});

	it('marks required fields and links the namespace error to its input', async () => {
		const { vm } = await setup('write');
		const status = screen.getByLabelText('Status *');
		const party = screen.getByLabelText('Party');

		expect(status).toHaveAttribute('aria-required', 'true');
		expect(party).toHaveAttribute('aria-required', 'false');
		expect(status.id).not.toBe(party.id);

		vm.addNamespace('legal');
		const input = await screen.findByLabelText('New namespace');
		await expect.poll(() => input.getAttribute('aria-invalid')).toBe('true');
		expect(document.getElementById(input.getAttribute('aria-describedby')!)).toHaveTextContent('two lowercase segments');
	});

	it('disables Save after a 412 so the stale ETag is not sent again', async () => {
		const { api } = await setup('write');
		await userEvent.type(screen.getByLabelText('Party'), '!');
		await api.putDocument('f', 'legal.contract', { status: 'signed', party: 'Theirs' });
		const save = screen.getByRole('button', { name: 'Save' });

		await userEvent.click(save);

		await screen.findByRole('alert');
		expect(save).toBeDisabled();
	});
});
