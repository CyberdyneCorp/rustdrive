import { describe, expect, it } from 'vitest';
import { FakeLabelsApi } from '$lib/models/labels/FakeLabelsApi';
import { ApiError } from '$lib/models/problem';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { FileLabelsVM } from './FileLabelsVM.svelte';

async function setup() {
	const api = new FakeLabelsApi();
	const legal = await api.createLabel({ name: 'legal', color: '#000000' });
	const finance = await api.createLabel({ name: 'finance', color: '#2e7d32' });
	api.addFile('f');
	await api.attachLabel('f', legal.id);
	const changed: string[] = [];
	const vm = new FileLabelsVM({ labels: api, onChanged: (id) => changed.push(id), timers: new FakeTimers() });
	await vm.open('f');
	return { api, vm, legal, finance, changed };
}

describe('FileLabelsVM', () => {
	it('shows the attached labels and offers the rest of the catalog', async () => {
		const { vm, legal, finance } = await setup();

		expect(vm.attached).toEqual([legal]);
		expect(vm.available).toEqual([finance]);
		expect(vm.readOnly).toBe(false);
	});

	it('attaches and detaches by ID, then reports the change', async () => {
		const { api, vm, legal, finance, changed } = await setup();

		expect(await vm.attach(finance)).toBe(true);
		expect(vm.attached.map((l) => l.name)).toEqual(['finance', 'legal']);
		expect(await api.labelsOf('f')).toHaveLength(2);

		expect(await vm.detach(legal)).toBe(true);
		expect(vm.attached).toEqual([finance]);
		expect(changed).toEqual(['f', 'f']);
	});

	it('turns read-only on a 403 instead of showing an error', async () => {
		const { api, vm, finance, changed } = await setup();
		api.readOnly.add('f');

		expect(await vm.attach(finance)).toBe(false);

		expect(vm.readOnly).toBe(true);
		expect(vm.errors.error).toBeNull();
		expect(vm.attached.map((l) => l.name)).toEqual(['legal']);
		expect(changed).toEqual([]);
		// Read-only: no further calls.
		api.readOnly.delete('f');
		expect(await vm.detach(finance)).toBe(false);
	});

	it('shows other failures and keeps the chips; a retry applies the change', async () => {
		const { api, vm, finance } = await setup();
		const attach = api.attachLabel.bind(api);
		api.attachLabel = () => Promise.reject(new ApiError({ status: 503, title: 'Unavailable', code: 'unavailable' }));

		expect(await vm.attach(finance)).toBe(false);
		expect(vm.errors.error).toMatchObject({ status: 503, retryable: true });
		expect(vm.attached.map((l) => l.name)).toEqual(['legal']);

		api.attachLabel = attach;
		await vm.errors.retry();
		expect(vm.attached.map((l) => l.name)).toEqual(['finance', 'legal']);
	});

	it('shows the labels when a failed open is retried', async () => {
		const { api, vm } = await setup();
		const labelsOf = api.labelsOf.bind(api);
		api.labelsOf = () => Promise.reject(new ApiError({ status: 503, title: 'Unavailable', code: 'unavailable' }));
		await vm.open('f');
		expect(vm.errors.error).toMatchObject({ status: 503, retryable: true });
		expect(vm.attached).toEqual([]);

		api.labelsOf = labelsOf;
		await vm.errors.retry();

		expect(vm.errors.error).toBeNull();
		expect(vm.attached.map((l) => l.name)).toEqual(['legal']);
		expect(vm.available.map((l) => l.name)).toEqual(['finance']);
	});

	it('attaches a catalog label by name in any case, or creates it first', async () => {
		const { api, vm } = await setup();

		expect(await vm.attachByName(' FINANCE ')).toBe(true);
		expect(vm.attached.map((l) => l.name)).toEqual(['finance', 'legal']);

		expect(await vm.attachByName('q4-board', '#1565c0')).toBe(true);
		expect((await api.listLabels()).map((l) => l.name)).toEqual(['finance', 'legal', 'q4-board']);
		expect(vm.attached.map((l) => l.name)).toEqual(['finance', 'legal', 'q4-board']);
		expect(vm.available).toEqual([]);
	});

	it('rejects an invalid new name without calling the API', async () => {
		const { api, vm } = await setup();

		expect(await vm.attachByName('with space')).toBe(false);

		expect(vm.inputError).toContain('64 letters');
		expect(await api.listLabels()).toHaveLength(2);
	});

	it('shows a guest the refusal to create a label', async () => {
		const { api, vm } = await setup();
		api.role = 'guest';

		expect(await vm.attachByName('new-one')).toBe(false);

		expect(vm.errors.error).toMatchObject({ status: 403 });
	});

	it('drops the answer for a file that is no longer open', async () => {
		const { api, vm } = await setup();
		api.addFile('g');
		let release!: () => void;
		const gate = new Promise<void>((resolve) => (release = resolve));
		const labelsOf = api.labelsOf.bind(api);
		api.labelsOf = async (id) => {
			if (id === 'f') await gate;
			return labelsOf(id);
		};
		const slow = vm.open('f');
		await vm.open('g');
		release();
		await slow;

		expect(vm.fileId).toBe('g');
		expect(vm.attached).toEqual([]);
	});
});
