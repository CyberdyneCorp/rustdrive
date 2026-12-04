import type { DriveApi } from '$lib/models/drive/DriveApi';
import type { Downloader } from '$lib/models/drive/download';
import type { DriveFile } from '$lib/models/drive/types';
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
