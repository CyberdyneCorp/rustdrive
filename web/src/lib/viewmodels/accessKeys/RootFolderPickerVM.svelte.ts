import type { DriveApi } from '$lib/models/drive/DriveApi';
import type { Drive } from '$lib/models/drive/types';
import type { ErrorPresenterVM } from '../ErrorPresenterVM.svelte';
import { DriveFolderTreeVM, type FolderNode } from '../drive/DriveFolderTreeVM.svelte';

/** A folder chosen as a credential's root. */
export interface PickedFolder {
	id: string;
	name: string;
}

export type PickerDriveApi = Pick<DriveApi, 'listDrives' | 'getFile' | 'listChildren'>;

function findNode(node: FolderNode | null, id: string): FolderNode | null {
	if (!node || node.folder.id === id) return node;
	for (const child of node.children ?? []) {
		const found = findNode(child, id);
		if (found) return found;
	}
	return null;
}

/**
 * The root-folder picker of the create dialog: the drives the caller can open, then the folder
 * tree of the chosen one. It offers only what the API lists, and the API lists only drives and
 * folders the caller can read, so an unreadable folder is never offered. A drive's root folder
 * stands for the whole drive.
 */
export class RootFolderPickerVM {
	drives = $state<Drive[]>([]);
	drive = $state<Drive | null>(null);
	readonly tree: DriveFolderTreeVM;
	readonly #api: PickerDriveApi;
	readonly #errors: ErrorPresenterVM;

	constructor(api: PickerDriveApi, errors: ErrorPresenterVM) {
		this.#api = api;
		this.#errors = errors;
		this.tree = new DriveFolderTreeVM(api, errors);
	}

	/** Loads every drive the caller can open. */
	async open(): Promise<void> {
		await this.#errors.run(async () => {
			const drives: Drive[] = [];
			let pageToken: string | undefined;
			do {
				const page = await this.#api.listDrives(pageToken);
				drives.push(...page.items);
				pageToken = page.nextPageToken;
			} while (pageToken);
			this.drives = drives;
		});
	}

	/** Shows the folder tree of one of the listed drives, with its root expanded. */
	async chooseDrive(driveId: string): Promise<void> {
		const drive = this.drives.find((d) => d.id === driveId);
		if (!drive) return;
		const root = await this.#errors.run(() => this.#api.getFile(drive.rootId));
		if (!root) return;
		this.drive = drive;
		this.tree.setRoot(root);
		if (this.tree.root) await this.tree.expand(this.tree.root);
	}

	/** The highlighted folder; a drive's root is named after the drive. */
	get picked(): PickedFolder | null {
		const id = this.tree.selectedId;
		const node = id ? findNode(this.tree.root, id) : null;
		if (!node || !this.drive) return null;
		const name = node === this.tree.root ? this.drive.name : node.folder.name;
		return { id: node.folder.id, name };
	}
}
