import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { ApiError } from '$lib/models/problem';
import { FakeRetentionApi } from '$lib/models/retention/FakeRetentionApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { draftOf, rulesOf } from './policyDraft';
import { FOLDER_NOT_FOUND, PREVIEW_EXPIRED, RetentionPoliciesVM } from './RetentionPoliciesVM.svelte';

async function setup() {
	const files = new FakeDriveApi();
	const drive = files.addDrive('Finance', 'manage', 'shared');
	const folder = files.addFolder(drive.rootId, 'Invoices');
	const api = new FakeRetentionApi();
	api.folders.add(folder.id);
	const vm = new RetentionPoliciesVM({ api, files, timers: new FakeTimers() });
	await vm.open();
	return { api, files, drive, folder, vm };
}

const INHERITED = { trashDays: null, versionKeepLast: null, versionKeepDays: null };
const scopes = (vm: RetentionPoliciesVM) => vm.policies.map((p) => vm.scopeName(p.scope));

/** Types a trash period into the open editor. */
function typeTrashDays(vm: RetentionPoliciesVM, days: string) {
	vm.editor!.draft.trashDays = { mode: 'set', value: days };
}

describe('policy drafts', () => {
	it('turn into every rule and back', () => {
		const rules = { trashDays: 'forever' as const, versionKeepLast: 5, versionKeepDays: null };
		expect(rulesOf(draftOf(rules))).toEqual({ rules });
		expect(rulesOf(draftOf(INHERITED))).toEqual({ rules: INHERITED });
	});

	it.each([
		['trashDays', '0'],
		['trashDays', '3651'],
		['trashDays', '1.5'],
		['versionKeepLast', ''],
		['versionKeepLast', '2147483648'],
		['versionKeepDays', '-1'],
		['versionKeepDays', '36501']
	] as const)('refuse %s = "%s"', (rule, value) => {
		const draft = draftOf(INHERITED);
		draft[rule] = { mode: 'set', value };
		expect(rulesOf(draft)).toEqual({ error: expect.any(String) });
	});
});

describe('RetentionPoliciesVM', () => {
	it('lists the scopes with the values that apply and where they come from', async () => {
		const { api, drive, folder, vm } = await setup();
		expect(scopes(vm)).toEqual(['Organization']);
		api.seed('tenant', { trashDays: 60 });
		api.seed(folder.id, { versionKeepLast: 5 });
		api.seed(drive.rootId, { trashDays: 'forever' });
		api.seed('not-mine', { trashDays: 90 });

		await vm.open();

		expect(scopes(vm).sort()).toEqual(['Finance', 'Folder not-mine', 'Invoices', 'Organization']);
		const { effective } = vm.policies.find((p) => p.scope === folder.id)!;
		expect(effective.trashDays.value).toBe(60);
		expect(vm.sourceText(folder.id, effective.trashDays.source)).toBe('From the organization');
		expect(vm.sourceText(folder.id, folder.id)).toBe('Set here');
		expect(vm.sourceText(folder.id, drive.rootId)).toBe('From Finance');
		expect(vm.sourceText('tenant', 'installation')).toBe('Installation default');
	});

	it('previews a shortening, confirms it with its token and shows it waiting', async () => {
		const { api, vm } = await setup();
		vm.edit(vm.policies[0]!);
		typeTrashDays(vm, '7');

		await vm.preview();
		expect(vm.editor!.previewed!.preview).toMatchObject({ shortens: true, due: { trashedItems: 12 } });
		expect(api.sent).toEqual([]);

		await vm.confirm();
		expect(api.sent).toEqual([
			{ scope: 'tenant', rules: { ...INHERITED, trashDays: 7 }, confirmationToken: expect.stringMatching(/^token-/) }
		]);
		expect(vm.editor).toBeNull();
		expect(vm.notice).toBe('scheduled');
		expect(vm.policies[0]!.pending?.effectiveAt).toBe('2026-12-19T12:00:00.000Z');
		expect(vm.policies[0]!.effective.trashDays.value).toBe(30);
	});

	it('sends every rule, so changing one keeps the others', async () => {
		const { api, folder, vm } = await setup();
		api.seed(folder.id, { trashDays: 60, versionKeepLast: 5, versionKeepDays: 90 });
		await vm.open();
		vm.edit(vm.policies[1]!);
		typeTrashDays(vm, '90');

		await vm.preview();
		expect(vm.editor!.previewed!.preview.shortens).toBe(false);
		await vm.confirm();

		expect(api.sent).toEqual([
			{ scope: folder.id, rules: { trashDays: 90, versionKeepLast: 5, versionKeepDays: 90 }, confirmationToken: null }
		]);
		expect(vm.notice).toBe('saved');
		expect(vm.policies[1]!.effective.trashDays.value).toBe(90);
	});

	it('asks for a new preview when the confirmation is not valid any more', async () => {
		const { api, vm } = await setup();
		vm.edit(vm.policies[0]!);
		typeTrashDays(vm, '7');
		await vm.preview();
		api.changeElsewhere();

		await vm.confirm();

		expect(vm.editor).toMatchObject({ previewed: null, formError: PREVIEW_EXPIRED });
		expect(vm.editor!.draft.trashDays.value).toBe('7');
		expect(vm.editorErrors.error).toBeNull();

		await vm.preview();
		await vm.confirm();
		expect(vm.notice).toBe('scheduled');
	});

	it('drops the preview after another failure and offers no retry with a token that may be spent', async () => {
		const { api, vm } = await setup();
		vm.edit(vm.policies[0]!);
		typeTrashDays(vm, '7');
		await vm.preview();
		api.failNext = new TypeError('network');

		await vm.confirm();

		expect(vm.editor!.previewed).toBeNull();
		expect(vm.editorErrors.error).toMatchObject({ retryable: false });
		await vm.confirm(); // nothing to confirm
		expect(api.sent).toEqual([]);
	});

	it('refuses wrong numbers and unchanged rules before any request', async () => {
		const { api, vm } = await setup();
		vm.edit(vm.policies[0]!);
		await vm.preview();
		expect(vm.editor!.formError).toBe('These rules are already in force.');
		typeTrashDays(vm, 'x');
		await vm.preview();
		expect(vm.editor!.formError).toContain('1 to 3650');
		expect(api.calls).toEqual(['policies']);
	});

	it('cancels a waiting change, and says when none was waiting', async () => {
		const { vm } = await setup();
		vm.edit(vm.policies[0]!);
		typeTrashDays(vm, '7');
		await vm.preview();
		await vm.confirm();
		const waiting = vm.policies[0]!;

		await vm.cancelPending(waiting);
		expect(vm.notice).toBe('cancelled');
		expect(vm.policies[0]!.pending).toBeNull();

		await vm.cancelPending(waiting);
		expect(vm.notice).toBe('not_waiting');
		expect(vm.errors.error).toBeNull();
	});

	it('opens the policy of a folder by ID or from the picker', async () => {
		const { drive, folder, vm } = await setup();
		await vm.editTypedFolder();
		expect(vm.folderError).toBe('Enter a folder ID.');
		for (const id of ['gone', 'a-file']) {
			vm.folderId = id;
			await vm.editTypedFolder();
			expect(vm.folderError).toBe(FOLDER_NOT_FOUND);
		}
		expect(vm.editor).toBeNull();

		vm.folderId = ` ${folder.id} `;
		await vm.editTypedFolder();
		expect(vm.editor!.policy.scope).toBe(folder.id);
		expect(vm.scopeName(folder.id)).toBe('Invoices');
		expect([vm.folderId, vm.folderError]).toEqual(['', null]);
		vm.closeEditor();

		await vm.openPicker();
		await vm.picker!.chooseDrive(drive.id);
		vm.picker!.tree.selectedId = folder.id;
		await vm.usePickedFolder();
		expect(vm.editor!.policy.scope).toBe(folder.id);
		expect(vm.picker).toBeNull();
	});

	it('shows a failed load with its error', async () => {
		const { api, vm } = await setup();
		api.failNext = new ApiError({ status: 503, title: 'Service Unavailable' });
		await vm.open();
		expect(vm.errors.error).toMatchObject({ status: 503, retryable: true });
		expect(vm.policies).toHaveLength(1);
	});
});
