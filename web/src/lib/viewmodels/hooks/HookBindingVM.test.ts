import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeHooksApi } from '$lib/models/hooks/FakeHooksApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { ErrorPresenterVM } from '../ErrorPresenterVM.svelte';
import { HookBindingVM } from './HookBindingVM.svelte';

const WASM = new Blob([new Uint8Array([0x00, 0x61, 0x73, 0x6d])]);

async function setup() {
	const api = new FakeHooksApi();
	const v1 = await api.upload('reject_executables', WASM);
	const v2 = await api.upload('reject_executables', WASM);
	const other = await api.upload('pdf_text', WASM);
	const binding = await api.createBinding({ componentId: v2.id, trigger: 'pre_commit', filter: { folderId: 'f1', mimeTypes: ['application/pdf'] } });
	let changed = 0;
	const errors = new ErrorPresenterVM(new FakeTimers());
	const vm = new HookBindingVM({
		api,
		binding,
		components: await api.components(),
		errors,
		files: new FakeDriveApi(),
		folderName: (id) => (id === 'f1' ? 'Inbox' : undefined),
		onChanged: async () => void changed++
	});
	return { api, v1, v2, other, vm, errors, changed: () => changed };
}

describe('HookBindingVM', () => {
	it('enables and disables the binding', async () => {
		const { api, vm } = await setup();
		await vm.setEnabled(true);
		expect(vm.binding.enabled).toBe(true);
		expect(api.bound[0]!.enabled).toBe(true);
		await vm.setEnabled(false);
		expect(api.bound[0]!.enabled).toBe(false);
	});

	it('offers only other versions of the same component, and rolls back to one', async () => {
		const { api, v1, other, vm, changed } = await setup();
		expect(vm.otherVersions.map((c) => c.id)).toEqual([v1.id]);

		await vm.rebind(other.id);
		expect(api.bound[0]!.componentId).not.toBe(other.id);
		await vm.rebind(v1.id);
		expect(vm.binding.componentId).toBe(v1.id);
		expect(api.bound[0]!.componentId).toBe(v1.id);
		expect(changed()).toBe(1);
	});

	it('edits the filter, priority and fail-open setting', async () => {
		const { api, vm } = await setup();
		expect(vm.folderName).toBe('Inbox');
		vm.startEdit();
		expect(vm.form!.draft).toMatchObject({ folder: { id: 'f1', name: 'Inbox' }, mimeTypes: 'application/pdf', priority: 0 });

		vm.form!.draft.priority = 1.5;
		expect(await vm.saveEdit()).toBe(false);
		expect(vm.form!.formError).toMatch(/whole number/);

		vm.form!.draft.priority = 3;
		vm.form!.draft.failOpen = true;
		vm.form!.clearFolder();
		vm.form!.draft.maxSize = Number.NaN;
		expect(await vm.saveEdit()).toBe(true);

		expect(vm.form).toBeNull();
		expect(api.bound[0]).toMatchObject({ priority: 3, failOpen: true, filter: { folderId: null, mimeTypes: ['application/pdf'], maxSize: null } });
	});

	it('keeps the edit form open when saving fails', async () => {
		const { api, vm, errors } = await setup();
		vm.startEdit();
		api.isAdmin = false;
		expect(await vm.saveEdit()).toBe(false);
		expect(vm.form).not.toBeNull();
		expect(errors.error?.status).toBe(403);
		vm.cancelEdit();
		expect(vm.form).toBeNull();
	});

	it('removes after a confirmation, also when it is already gone', async () => {
		const { api, vm, changed } = await setup();
		vm.askRemove();
		vm.cancelRemove();
		expect(vm.confirmingRemove).toBe(false);
		vm.askRemove();
		await api.removeBinding(vm.binding.id);
		await vm.confirmRemove();

		expect(vm.confirmingRemove).toBe(false);
		expect(changed()).toBe(1);
	});
});
