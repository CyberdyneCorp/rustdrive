import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeHooksApi } from '$lib/models/hooks/FakeHooksApi';
import type { HooksApi } from '$lib/models/hooks/HooksApi';
import { ADMIN_HOOKS, type HookRunResult, type HookTestResult } from '$lib/models/hooks/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { HooksAdminVM } from './HooksAdminVM.svelte';

const WASM_BYTES = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x0d, 0x00, 0x01, 0x00]);

/** Wraps `fake` so every hook API call is recorded by method name. */
function recorded(fake: FakeHooksApi): { api: HooksApi; calls: string[] } {
	const calls: string[] = [];
	const api = new Proxy(fake, {
		get(target, property, receiver) {
			const value = Reflect.get(target, property, receiver);
			if (typeof value !== 'function') return value;
			return (...args: unknown[]) => {
				calls.push(String(property));
				return value.apply(target, args);
			};
		}
	});
	return { api, calls };
}

function setup(permissions: () => Promise<readonly string[]> = async () => [ADMIN_HOOKS]) {
	const fake = new FakeHooksApi();
	const { api, calls } = recorded(fake);
	const files = new FakeDriveApi();
	const vm = new HooksAdminVM({ api, permissions, files, timers: new FakeTimers() });
	return { fake, calls, files, vm };
}

function wasmFile(name = 'reject.wasm'): File {
	return new File([WASM_BYTES], name, { type: 'application/wasm' });
}

async function uploaded(vm: HooksAdminVM, name = 'reject_executables') {
	vm.uploadName = name;
	vm.uploadFile = wasmFile();
	expect(await vm.upload()).toBe(true);
}

describe('HooksAdminVM', () => {
	it('is not authorized without drive.admin.hooks and makes no hook call', async () => {
		const { calls, vm } = setup(async () => ['drive.webhooks.manage']);
		await vm.open();

		expect(vm.authorized).toBe(false);
		await vm.reload();
		expect(calls).toEqual([]);
	});

	it('makes no hook call while the permissions cannot be loaded, and retries the whole check', async () => {
		let fail = true;
		const { calls, vm } = setup(async () => {
			if (fail) throw new TypeError('offline');
			return [ADMIN_HOOKS];
		});
		await vm.open();
		expect(vm.authorized).toBeNull();
		expect(vm.errors.error?.retryable).toBe(true);
		expect(calls).toEqual([]);

		fail = false;
		await vm.errors.retry();
		expect(vm.authorized).toBe(true);
		expect(vm.loaded).toBe(true);
		expect(calls.sort()).toEqual(['bindings', 'components']);
	});

	it('uploads a component, selects it, and tests it on a sample', async () => {
		const { fake, vm } = setup();
		await vm.open();
		await uploaded(vm);

		expect(vm.components.map((c) => `${c.name} v${c.version}`)).toEqual(['reject_executables v1']);
		expect(vm.selected?.id).toBe(fake.stored[0]!.id);
		expect(vm.uploadName).toBe('');

		const result: HookTestResult = {
			preCommit: { outcome: 'rejected', reason: 'executables are not allowed', metadata: { kind: 'pe' } as unknown as HookRunResult['metadata'], labels: [], annotations: [], logs: [{ level: 2, message: 'MZ header' }], fuel: 1200, durationMs: 4 },
			postCommit: null
		};
		fake.testResult = result;
		fake.runLog.set(fake.stored[0]!.id, [{ id: 'r1', trigger: 'test', outcome: 'rejected', reason: 'executables are not allowed', fuel: 1200, durationMs: 4, at: fake.now() }]);
		vm.sample = new File(['MZ'], 'setup.exe', { type: 'application/x-msdownload' });
		expect(await vm.test()).toBe(true);

		expect(vm.testResult).toEqual(result);
		expect(fake.tests).toEqual([[fake.stored[0]!.id, 'setup.exe']]);
		expect(vm.runs.map((r) => r.id)).toEqual(['r1']);
	});

	it('checks the name and file before uploading, and shows an invalid component', async () => {
		const { calls, vm } = setup();
		await vm.open();
		calls.length = 0;

		vm.uploadName = 'Bad-Name';
		vm.uploadFile = wasmFile();
		expect(await vm.upload()).toBe(false);
		expect(vm.uploadError).toMatch(/lowercase/);
		vm.uploadName = 'ok';
		vm.uploadFile = null;
		expect(await vm.upload()).toBe(false);
		expect(vm.uploadError).toMatch(/wasm/);
		expect(calls).toEqual([]);

		vm.uploadFile = new File(['not wasm'], 'x.wasm');
		expect(await vm.upload()).toBe(false);
		expect(vm.errors.error).toMatchObject({ status: 422, code: 'invalid_component' });
	});

	it('creates a binding for the selected version, with its filter', async () => {
		const { fake, files, vm } = setup();
		const drive = files.addDrive('Team');
		const folder = files.addFolder(drive.rootId, 'Inbox');
		await vm.open();
		await uploaded(vm);

		vm.openNewBinding();
		const form = vm.newBinding!;
		expect(form.draft.componentId).toBe(vm.selected!.id);
		form.draft.mimeTypes = 'application/x-msdownload, application/x-elf';
		form.draft.minSize = 2;
		form.draft.maxSize = 1;
		expect(await vm.createBinding()).toBe(false);
		expect(form.formError).toMatch(/smallest/);

		form.draft.maxSize = null;
		form.draft.priority = 5;
		form.draft.failOpen = true;
		await form.openPicker();
		await form.picker!.chooseDrive(drive.id);
		form.picker!.tree.select(form.picker!.tree.root!.children![0]!);
		form.usePickedFolder();
		expect(await vm.createBinding()).toBe(true);

		expect(vm.newBinding).toBeNull();
		expect(fake.bound[0]).toMatchObject({
			trigger: 'pre_commit',
			priority: 5,
			enabled: false,
			failOpen: true,
			filter: { folderId: folder.id, mimeTypes: ['application/x-msdownload', 'application/x-elf'], minSize: 2, maxSize: null }
		});
		expect(vm.bindings).toHaveLength(1);
		expect(vm.components[0]!.state).toBe('bound');
		expect(vm.bindings[0]!.folderName).toBe('Inbox');
	});

	it('sends failOpen false for a post-commit binding', async () => {
		const { vm, fake } = setup();
		await vm.open();
		await uploaded(vm);
		vm.openNewBinding();
		const form = vm.newBinding!;
		form.draft.failOpen = true;
		form.draft.trigger = 'post_commit';
		expect(await vm.createBinding()).toBe(true);
		expect(fake.bound[0]).toMatchObject({ trigger: 'post_commit', failOpen: false });
	});

	it('names a binding by its component version', async () => {
		const { vm } = setup();
		await vm.open();
		await uploaded(vm);
		expect(vm.componentLabel(vm.selected!.id)).toBe('reject_executables v1');
		expect(vm.componentLabel('gone')).toBe('A removed component');
	});
});
