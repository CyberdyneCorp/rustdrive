import type { DriveApi } from '$lib/models/drive/DriveApi';
import type { Downloader } from '$lib/models/drive/download';
import type { DriveFile } from '$lib/models/drive/types';
import type { PickedFile } from '$lib/models/upload/pickedFile';
import { presentError } from '../presentError';
import { placeUploads } from '../upload/placeUploads';
import type { UploadQueueVM } from '../upload/UploadQueueVM.svelte';
import { forEachItem, type OperationFailure } from './driveBatch';
import type { DriveSelection } from './DriveSelection.svelte';

/** What the operations act on: the browser's open folder and selection. */
export interface OperationsHost {
	readonly folder: DriveFile | null;
	readonly selectedItems: DriveFile[];
	readonly selection: DriveSelection;
	refresh(): Promise<void>;
}

/**
 * File operations in the open folder: create folder, rename, star, download, and move, copy or
 * trash the selected items. A failed item (such as a name conflict) is listed in `failures` and keeps its
 * old state; the others go ahead. After each operation the folder reloads.
 */
export class DriveOperationsVM {
	failures = $state<OperationFailure[]>([]);
	busy = $state(false);

	readonly #api: DriveApi;
	readonly #host: OperationsHost;
	readonly #downloader: Downloader;

	constructor(api: DriveApi, host: OperationsHost, downloader: Downloader) {
		this.#api = api;
		this.#host = host;
		this.#downloader = downloader;
	}

	/** Saves the file's current content under its name. */
	async download(file: DriveFile): Promise<boolean> {
		this.failures = await forEachItem([file], (item) => this.#downloader.download(item.id, item.name));
		return this.failures.length === 0;
	}

	/**
	 * Queues files for upload into the open folder. Files picked or dropped inside folders go into
	 * the same folders here, created first (or reused when they exist). `picked` may still be
	 * reading (a dropped folder). Resolves to true when every file was queued; when reading the
	 * drop or creating a folder fails, nothing is queued and the failure is listed.
	 */
	async upload(picked: PickedFile[] | Promise<PickedFile[]>, queue: Pick<UploadQueueVM, 'add'>): Promise<boolean> {
		const parent = this.#host.folder;
		if (!parent) return false;
		this.busy = true;
		let files: PickedFile[] = [];
		try {
			files = await picked;
			const placement = await placeUploads(this.#api, parent.id, files);
			for (const [folderId, group] of placement.files) queue.add(group, folderId);
			this.failures = [];
			if (placement.createdFolders > 0) await this.#host.refresh();
			return files.length > 0;
		} catch (error) {
			const name = files.find((item) => item.folders.length > 0)?.folders[0] ?? parent.name;
			this.failures = [{ name, error: presentError(error) }];
			await this.#host.refresh();
			return false;
		} finally {
			this.busy = false;
		}
	}

	/** Resolves to true when the folder was created. */
	createFolder(name: string): Promise<boolean> {
		const parent = this.#host.folder;
		const trimmed = name.trim();
		if (!parent || trimmed === '') return Promise.resolve(false);
		return this.#run([{ name: trimmed }], (item) => this.#api.createFolder(parent.id, item.name));
	}

	/** Resolves to true when the item was renamed; on a conflict it keeps its old name. */
	rename(file: DriveFile, name: string): Promise<boolean> {
		const trimmed = name.trim();
		if (trimmed === '' || trimmed === file.name) return Promise.resolve(false);
		return this.#run([file], (item) => this.#api.updateFile(item.id, { name: trimmed }));
	}

	toggleStar(file: DriveFile): Promise<boolean> {
		return this.#run([file], (item) => this.#api.updateFile(item.id, { starred: !item.starred }));
	}

	moveSelected(targetFolderId: string): Promise<boolean> {
		return this.#runOnSelection((item) => this.#api.updateFile(item.id, { parentId: targetFolderId }));
	}

	copySelected(targetFolderId: string): Promise<boolean> {
		return this.#runOnSelection((item) => this.#api.copyFile(item.id, { parentId: targetFolderId }));
	}

	trashSelected(): Promise<boolean> {
		return this.#runOnSelection((item) => this.#api.trashFile(item.id));
	}

	dismissFailures(): void {
		this.failures = [];
	}

	async #runOnSelection(operation: (item: DriveFile) => Promise<unknown>): Promise<boolean> {
		const ok = await this.#run(this.#host.selectedItems, operation);
		if (ok) this.#host.selection.clear();
		return ok;
	}

	/** Resolves to true when every item succeeded. */
	async #run<T extends { name: string }>(items: T[], operation: (item: T) => Promise<unknown>): Promise<boolean> {
		if (items.length === 0) return false;
		this.busy = true;
		try {
			this.failures = await forEachItem(items, operation);
			if (this.failures.length < items.length) await this.#host.refresh();
			return this.failures.length === 0;
		} finally {
			this.busy = false;
		}
	}
}
