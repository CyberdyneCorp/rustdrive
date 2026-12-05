import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import type { DriveFile, ListOptions, Page } from '$lib/models/drive/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { ErrorPresenterVM } from '../ErrorPresenterVM.svelte';
import { RootFolderPickerVM } from './RootFolderPickerVM.svelte';

/** A drive API that, like the server, leaves folders the caller cannot read out of listings. */
class ReadableOnlyDriveApi extends FakeDriveApi {
	readonly unreadable = new Set<string>();

	override async listChildren(parentId: string, options?: ListOptions): Promise<Page<DriveFile>> {
		const page = await super.listChildren(parentId, options);
		return { ...page, items: page.items.filter((file) => !this.unreadable.has(file.id)) };
	}
}

function setup() {
	const api = new ReadableOnlyDriveApi();
	const team = api.addDrive('Team', 'read', 'shared');
	const picker = new RootFolderPickerVM(api, new ErrorPresenterVM(new FakeTimers()));
	return { api, team, picker };
}

describe('RootFolderPickerVM', () => {
	it('offers the listed drives, then only the folders the API lists in the chosen one', async () => {
		const { api, team, picker } = setup();
		const projects = api.addFolder(team.rootId, 'Projects');
		const secret = api.addFolder(team.rootId, 'Board');
		api.addFile(team.rootId, 'notes.txt');
		api.unreadable.add(secret.id);

		await picker.open();
		expect(picker.drives.map((d) => d.name)).toEqual(['Team']);
		await picker.chooseDrive(team.id);

		expect(picker.tree.root?.expanded).toBe(true);
		expect(picker.tree.root?.children?.map((n) => n.folder.name)).toEqual(['Projects']);
		picker.tree.select(picker.tree.root!.children![0]!);
		expect(picker.picked).toEqual({ id: projects.id, name: 'Projects' });
	});

	it('names a drive root after the drive, and picks nothing before a selection', async () => {
		const { team, picker } = setup();
		await picker.open();
		await picker.chooseDrive(team.id);
		expect(picker.picked).toBeNull();

		picker.tree.select(picker.tree.root!);
		expect(picker.picked).toEqual({ id: team.rootId, name: 'Team' });
	});

	it('ignores a drive that was not listed', async () => {
		const { picker, api } = setup();
		await picker.open();
		await picker.chooseDrive('drive-unknown');
		expect(picker.drive).toBeNull();
		expect(api.calls).not.toContain('getFile:drive-unknown');
	});
});
