import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeLegalHoldsApi } from '$lib/models/legalHolds/FakeLegalHoldsApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { holdDraftError, emptyHoldDraft, typedTarget } from './holdDraft';
import { LegalHoldsVM } from './LegalHoldsVM.svelte';

const FILE = '0197a000-0000-7000-8000-000000000001';
const FOLDER = '0197a000-0000-7000-8000-000000000002';
const DRIVE = '0197a000-0000-7000-8000-000000000003';
const ROOT = '0197a000-0000-7000-8000-000000000004';
const UNKNOWN = '0197a000-0000-7000-8000-00000000000f';

async function setup() {
	const api = new FakeLegalHoldsApi();
	api.nodes.set(FILE, 'file').set(FOLDER, 'folder').set(ROOT, 'drive');
	api.drives.set(DRIVE, ROOT);
	api.users.add('bob');
	const files = new FakeDriveApi();
	const vm = new LegalHoldsVM({ api, files, timers: new FakeTimers() });
	await vm.open();
	return { api, files, vm };
}

/** Places a hold on FILE through the form. */
async function place(vm: LegalHoldsVM, name = 'Case 7', id = FILE) {
	vm.startHold();
	Object.assign(vm.draft!, { name, reason: 'litigation', id });
	await vm.saveHold();
}

const names = (vm: LegalHoldsVM) => vm.holds.map((hold) => hold.name);

describe('hold drafts', () => {
	it('take IDs of nodes and drives, and any user ID', () => {
		expect(typedTarget('node', ` ${FILE} `)).toMatchObject({ on: { nodeId: FILE } });
		expect(typedTarget('drive', DRIVE)).toMatchObject({ on: { driveId: DRIVE } });
		expect(typedTarget('user', 'bob')).toMatchObject({ on: { user: 'bob' } });
		expect(typedTarget('node', 'report.pdf')).toEqual({ error: 'This is not a file or folder ID.' });
		expect(typedTarget('user', ' ')).toEqual({ error: 'Enter a user ID.' });
	});

	it('need a name, a reason and at least one target, within the limits', () => {
		const draft = emptyHoldDraft(null);
		expect(holdDraftError(draft)).toContain('name');
		draft.name = '😀'.repeat(200);
		expect(holdDraftError(draft)).toContain('reason');
		draft.reason = 'x'.repeat(2001);
		expect(holdDraftError(draft)).toContain('reason');
		draft.reason = 'litigation';
		expect(holdDraftError(draft)).toBe('Add at least one target.');
		draft.targets = Array.from({ length: 1001 }, (_, i) => ({ on: { user: String(i) }, label: '' }));
		expect(holdDraftError(draft)).toBe('A hold has at most 1000 targets.');
		draft.targets.pop();
		expect(holdDraftError(draft)).toBeNull();
	});
});

describe('LegalHoldsVM', () => {
	it('places a hold on a file, a drive and a user, each once', async () => {
		const { api, vm } = await setup();
		vm.startHold();
		const draft = vm.draft!;
		Object.assign(draft, { name: ' Case 7 ', reason: 'litigation' });
		for (const [kind, id] of [['node', FILE], ['node', FILE], ['drive', DRIVE], ['user', 'bob']] as const) {
			Object.assign(draft, { kind, id });
			expect(vm.addTyped()).toBe(true);
		}
		expect(draft.targets).toHaveLength(3);

		await vm.saveHold();

		expect(vm.draft).toBeNull();
		expect(vm.holds[0]).toMatchObject({ name: 'Case 7', targets: 3 });
		expect(vm.notice).toEqual({ kind: 'placed', name: 'Case 7', added: 3, partlyDeleted: [] });
		expect((await api.targets(vm.holds[0]!.id)).items.map((t) => t.target)).toEqual([
			{ kind: 'file', nodeId: FILE },
			{ kind: 'drive', nodeId: ROOT },
			{ kind: 'user', user: 'bob' }
		]);
	});

	it('reports the targets a permanent delete had started on, until dismissed', async () => {
		const { api, vm } = await setup();
		api.deleting.add(FOLDER);
		await place(vm, 'Case 7', FOLDER);
		expect(vm.notice!.partlyDeleted).toEqual([{ kind: 'folder', nodeId: FOLDER }]);
		await vm.show('all');
		expect(vm.notice).not.toBeNull();
		vm.dismissNotice();
		expect(vm.notice).toBeNull();
	});

	it('keeps the form with its answer when a target is refused', async () => {
		const { vm } = await setup();
		await place(vm, 'Case 7', UNKNOWN);
		expect(vm.draft!.formError).toBe('A file, folder or drive was not found. Check the IDs.');
		expect(vm.dialogErrors.error).toBeNull();
		vm.removeTarget(vm.draft!.targets[0]!);
		Object.assign(vm.draft!, { kind: 'user', id: 'eve' });
		await vm.saveHold();
		expect(vm.draft!.formError).toContain('A user was not found');
		expect(vm.holds).toEqual([]);
	});

	it('offers no retry of a placement whose outcome is not known', async () => {
		const { api, vm } = await setup();
		api.failNext = new TypeError('network');
		await place(vm);
		expect(vm.dialogErrors.error).toMatchObject({ retryable: false });
		expect(vm.draft!.targets).toHaveLength(1);
	});

	it('adds targets to a hold, from the folder picker too', async () => {
		const { api, files, vm } = await setup();
		await place(vm);
		const drive = files.addDrive('Finance');
		const folder = files.addFolder(drive.rootId, 'Invoices');
		api.nodes.set(folder.id, 'folder');

		vm.startHold(vm.holds[0]!);
		await vm.openPicker();
		await vm.picker!.chooseDrive(drive.id);
		vm.picker!.tree.selectedId = folder.id;
		vm.usePickedFolder();
		expect(vm.draft!.targets).toEqual([{ on: { nodeId: folder.id }, label: 'Invoices' }]);
		vm.draft!.id = FILE; // on the hold already
		await vm.saveHold();

		expect(vm.notice).toMatchObject({ kind: 'extended', added: 1 });
		expect(vm.holds[0]!.targets).toBe(2);
	});

	it('lifts only with the name typed and a reason', async () => {
		const { api, vm } = await setup();
		await place(vm);
		vm.startLift(vm.holds[0]!);
		const lifting = vm.lifting!;
		lifting.confirmName = 'case 7';
		expect(vm.canLift).toBe(false);
		await vm.lift();
		lifting.confirmName = 'Case 7';
		expect(vm.canLift).toBe(true);
		await vm.lift();
		expect(lifting.formError).toContain('Enter a reason');
		expect(api.calls.some((call) => call.startsWith('release'))).toBe(false);

		lifting.reason = 'settled';
		await vm.lift();

		expect(vm.lifting).toBeNull();
		expect(vm.notice).toMatchObject({ kind: 'lifted', name: 'Case 7' });
		expect(vm.holds).toEqual([]);
		await vm.show('all');
		expect(vm.holds[0]!.release).toMatchObject({ by: 'ada', reason: 'settled' });
	});

	it('says when a hold is lifted already', async () => {
		const { vm } = await setup();
		await place(vm);
		const hold = vm.holds[0]!;
		for (let i = 0; i < 2; i += 1) {
			vm.startLift(hold);
			Object.assign(vm.lifting!, { confirmName: 'Case 7', reason: 'settled' });
			await vm.lift();
		}
		expect(vm.lifting!.formError).toBe('This hold is already lifted.');
		vm.closeDialog();
		vm.startHold(hold);
		vm.draft!.id = FILE;
		await vm.saveHold();
		expect(vm.draft!.formError).toContain('already lifted');
	});

	it('pages the holds and the targets, and looks no target up', async () => {
		const { api, files, vm } = await setup();
		api.pageSize = 1;
		await place(vm, 'Case 1');
		await place(vm, 'Case 2');
		api.derive(vm.holds[0]!.id, { kind: 'folder', nodeId: FOLDER });
		await vm.open();
		expect(names(vm)).toEqual(['Case 2']);
		await vm.loadMore();
		expect(names(vm)).toEqual(['Case 2', 'Case 1']);

		await vm.openTargets(vm.holds[0]!);
		await vm.loadMoreTargets();
		expect(vm.opened!.targets.map((t) => [t.target.nodeId, t.derived])).toEqual([
			[FILE, false],
			[FOLDER, true]
		]);
		expect(vm.opened!.nextPageToken).toBeUndefined();
		expect(files.calls).toEqual([]);
	});
});
