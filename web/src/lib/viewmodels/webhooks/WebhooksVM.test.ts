import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeWebhooksApi } from '$lib/models/webhooks/FakeWebhooksApi';
import { MANAGE_WEBHOOKS, type CreatedWebhook, type NewWebhook } from '$lib/models/webhooks/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { WebhooksVM } from './WebhooksVM.svelte';

function setup(permissions: readonly string[] | Error = [MANAGE_WEBHOOKS]) {
	const api = new FakeWebhooksApi();
	const files = new FakeDriveApi();
	const copied: string[] = [];
	const vm = new WebhooksVM({
		api,
		files,
		permissions: async () => {
			if (permissions instanceof Error) throw permissions;
			return permissions;
		},
		clipboard: { writeText: async (text) => void copied.push(text) },
		timers: new FakeTimers()
	});
	return { api, files, copied, vm };
}

async function createOne(vm: WebhooksVM, targetUrl = 'https://hooks.example.com/rd') {
	vm.openCreate();
	vm.draft.targetUrl = targetUrl;
	expect(await vm.save()).toBe(true);
}

describe('WebhooksVM', () => {
	it('lists subscriptions and allows writes with drive.webhooks.manage', async () => {
		const { api, vm } = setup();
		await api.create({ targetUrl: 'https://a.example/', filter: {} });
		await vm.open();

		expect(vm.loaded).toBe(true);
		expect(vm.canManage).toBe(true);
		expect(vm.webhooks.map((w) => w.targetUrl)).toEqual(['https://a.example/']);
	});

	it('hides every write without drive.webhooks.manage, but still lists', async () => {
		const { api, vm } = setup(['drive.read']);
		const { id } = await api.create({ targetUrl: 'https://a.example/', filter: {} });
		await vm.open();

		expect(vm.canManage).toBe(false);
		expect(vm.webhooks).toHaveLength(1);
		vm.openCreate();
		expect(vm.dialogOpen).toBe(false);
		vm.openEdit(vm.webhooks[0]!);
		expect(vm.dialogOpen).toBe(false);
		vm.askDelete(vm.webhooks[0]!);
		expect(vm.confirming).toBeNull();
		await vm.setActive(vm.webhooks[0]!, false);
		expect((await api.get(id)).status).toBe('active');
	});

	it('keeps writes hidden and lists when the permission lookup fails', async () => {
		const { api, vm } = setup(new TypeError('offline'));
		await api.create({ targetUrl: 'https://a.example/', filter: {} });
		await vm.open();

		expect(vm.canManage).toBe(false);
		expect(vm.webhooks).toHaveLength(1);
		expect(vm.errors.error).not.toBeNull();
	});

	it('shows the signing secret once and forgets it when the dialog closes', async () => {
		const { api, vm, copied } = setup();
		await vm.open();
		await createOne(vm);

		const secret = api.secrets[0]!;
		expect(vm.created?.secret).toBe(secret);
		await vm.copy();
		expect(copied).toEqual([secret]);
		expect(vm.copied).toBe(true);
		expect(JSON.stringify(vm.webhooks)).not.toContain(secret);

		vm.closeDialog();
		expect(vm.created).toBeNull();
		vm.openCreate();
		expect(vm.created).toBeNull();
	});

	it('drops the secret of a create that resolves after its dialog closed', async () => {
		const { api, vm } = setup();
		await vm.open();
		let release!: () => void;
		const gate = new Promise<void>((resolve) => (release = resolve));
		const create = api.create.bind(api);
		api.create = async (input: NewWebhook): Promise<CreatedWebhook> => {
			await gate;
			return create(input);
		};
		vm.openCreate();
		vm.draft.targetUrl = 'https://a.example/';
		const saving = vm.save();
		vm.closeDialog();
		release();

		expect(await saving).toBe(false);
		expect(vm.created).toBeNull();
		expect(vm.webhooks).toHaveLength(1);
	});

	it('checks the draft before sending, and shows the egress refusal', async () => {
		const { api, vm } = setup();
		await vm.open();
		vm.openCreate();
		vm.draft.targetUrl = 'https://user:pw@hooks.example.com/';
		expect(await vm.save()).toBe(false);
		expect(vm.formError).toMatch(/https/);
		expect(api.webhooks).toHaveLength(0);

		// Plain http goes to the server, whose egress guard refuses it unless allowed.
		vm.draft.targetUrl = 'http://hooks.example.com/';
		expect(await vm.save()).toBe(false);
		expect(vm.formError).toBeNull();
		expect(vm.errors.error).toMatchObject({ status: 422, code: 'egress_blocked' });

		vm.draft.targetUrl = 'https://169.254.169.254/latest';
		expect(await vm.save()).toBe(false);
		expect(vm.errors.error).toMatchObject({ status: 422, code: 'egress_blocked' });
		expect(vm.created).toBeNull();
	});

	it('creates with a filter of kinds, MIME types and a picked folder', async () => {
		const { api, files, vm } = setup();
		const drive = files.addDrive('Team');
		const folder = files.addFolder(drive.rootId, 'Invoices');
		api.readable.add(folder.id);
		await vm.open();
		vm.openCreate();
		vm.draft.targetUrl = 'https://a.example/';
		vm.draft.kinds = 'file.created, file.renamed file.created';
		vm.draft.mimeTypes = 'application/pdf';
		await vm.openPicker();
		await vm.picker!.chooseDrive(drive.id);
		vm.picker!.tree.select(vm.picker!.tree.root!.children![0]!);
		vm.usePickedFolder();
		expect(vm.draft.folders).toEqual([{ id: folder.id, name: 'Invoices' }]);
		expect(await vm.save()).toBe(true);

		expect(api.webhooks[0]!.filter).toEqual({
			driveIds: [],
			folderIds: [folder.id],
			kinds: ['file.created', 'file.renamed'],
			mimeTypes: ['application/pdf']
		});
	});

	it('edits the target and filter, keeping drive IDs set through the API', async () => {
		const { api, files, vm } = setup();
		const drive = files.addDrive('Team');
		const folder = files.addFolder(drive.rootId, 'Invoices');
		api.readable.add('drive-1').add(folder.id);
		await api.create({ targetUrl: 'https://a.example/', filter: { driveIds: ['drive-1'], folderIds: [folder.id], kinds: ['file.created'] } });
		await vm.open();
		expect(vm.folderNames[folder.id]).toBe('Invoices');

		vm.openEdit(vm.webhooks[0]!);
		expect(vm.draft).toMatchObject({ targetUrl: 'https://a.example/', kinds: 'file.created', folders: [{ id: folder.id, name: 'Invoices' }] });
		vm.draft.targetUrl = 'https://b.example/';
		vm.removeFolder(folder.id);
		expect(await vm.save()).toBe(true);

		expect(vm.dialogOpen).toBe(false);
		expect(vm.created).toBeNull();
		expect(vm.webhooks[0]).toMatchObject({ targetUrl: 'https://b.example/', filter: { driveIds: ['drive-1'], folderIds: [] } });
	});

	it('disables and re-enables a subscription', async () => {
		const { vm } = setup();
		await vm.open();
		await createOne(vm);
		vm.closeDialog();

		await vm.setActive(vm.webhooks[0]!, false);
		expect(vm.webhooks[0]).toMatchObject({ status: 'disabled', disabledReason: 'owner' });
		await vm.setActive(vm.webhooks[0]!, true);
		expect(vm.webhooks[0]).toMatchObject({ status: 'active', disabledReason: null });
	});

	it('deletes after a confirmation, also when it is already gone', async () => {
		const { api, vm } = setup();
		await vm.open();
		await createOne(vm);
		await createOne(vm, 'https://b.example/');
		vm.closeDialog();
		const [b, a] = vm.webhooks;

		vm.askDelete(a!);
		vm.cancelDelete();
		expect(vm.webhooks).toHaveLength(2);
		vm.askDelete(a!);
		await vm.confirmDelete();
		await api.remove(b!.id);
		await vm.showDeliveries(b!);
		vm.askDelete(b!);
		await vm.confirmDelete();

		expect(vm.webhooks).toHaveLength(0);
		expect(vm.log).toBeNull();
		expect(vm.errors.error).toBeNull();
	});

	it("opens a subscription's delivery log with replay only for managers", async () => {
		const { api, vm } = setup();
		const { id } = await api.create({ targetUrl: 'https://a.example/', filter: {} });
		api.logs.set(id, [{ webhookId: 'msg_1', kind: 'file.created', attempt: 1, status: 'succeeded', at: api.now() }]);
		await vm.open();

		await vm.showDeliveries(vm.webhooks[0]!);
		expect(vm.log?.deliveries).toHaveLength(1);
		expect(vm.log?.canReplay).toBe(true);
		vm.closeDeliveries();
		expect(vm.log).toBeNull();
	});
});
