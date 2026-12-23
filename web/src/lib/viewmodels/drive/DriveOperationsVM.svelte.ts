import type { DriveApi } from '$lib/models/drive/DriveApi';
import type { Downloader } from '$lib/models/drive/download';
import { isFolder, type DriveFile, type FolderTarget } from '$lib/models/drive/types';
import type { PickedFile } from '$lib/models/upload/pickedFile';
import { presentError } from '../presentError';
import { placeUploads } from '../upload/placeUploads';
import type { UploadQueueVM } from '../upload/UploadQueueVM.svelte';
import { forEachItem, type OperationFailure } from './driveBatch';
import type { DriveSelection } from './DriveSelection.svelte';
import { MoveLog, type MoveReport } from './MoveLog.svelte';

/** What the operations act on: the browser's open folder and selection. */
export interface OperationsHost {
	readonly folder: DriveFile | null;
	readonly selectedItems: DriveFile[];
	readonly selection: DriveSelection;
	refresh(): Promise<void>;
	refreshTree(folderIds: readonly string[]): Promise<void>;
}

/**
 * File operations in the open folder: create folder, rename, star, download, and move, copy or
 * trash given items or the selected ones. A failed item (such as a name conflict) is listed in
 * `failures` and keeps its old state; the others go ahead. After each operation the folder
 * reloads. The last move, to a folder or the trash, is kept in `moved` until the next operation,
 * so it can be undone.
 */
export class DriveOperationsVM {
	failures = $state<OperationFailure[]>([]);
	busy = $state(false);

	readonly #api: DriveApi;
	readonly #host: OperationsHost;
	readonly #downloader: Downloader;
	readonly #moves: MoveLog;

	constructor(api: DriveApi, host: OperationsHost, downloader: Downloader, moves = new MoveLog()) {
		this.#api = api;
		this.#host = host;
		this.#downloader = downloader;
		this.#moves = moves;
	}

	/** The last move, while it can be undone. */
	get moved(): MoveReport | null {
		return this.#moves.last;
	}

	/** Saves the file's current content under its name. */
	async download(file: DriveFile): Promise<boolean> {
		this.dismissMoved();
		this.failures = await forEachItem([file], (item) => this.#downloader.download(item.id, item.name));
		return this.failures.length === 0;
	}

	/**
	 * Queues files for upload into `parent`, or the open folder. Files picked or dropped inside
	 * folders go into the same folders there, created first (or reused when they exist). `picked` may still be
	 * reading (a dropped folder). Resolves to true when every file was queued; when reading the
	 * drop or creating a folder fails, nothing is queued and the failure is listed.
	 */
	async upload(
		picked: PickedFile[] | Promise<PickedFile[]>,
		queue: Pick<UploadQueueVM, 'add'>,
		parent: FolderTarget | null = this.#host.folder
	): Promise<boolean> {
		if (!parent) return false;
		this.dismissMoved();
		this.busy = true;
		let files: PickedFile[] = [];
		try {
			files = await picked;
			const placement = await placeUploads(this.#api, parent.id, files);
			for (const [folderId, group] of placement.files) queue.add(group, folderId);
			this.failures = [];
			if (placement.createdFolders > 0) await this.#reload([parent.id]);
			return files.length > 0;
		} catch (error) {
			const name = files.find((item) => item.folders.length > 0)?.folders[0] ?? parent.name;
			this.failures = [{ name, error: presentError(error) }];
			await this.#reload([parent.id]);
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

	/** Moves the items into `target` and reports the ones that changed folder in `moved`. */
	async moveItems(items: DriveFile[], target: FolderTarget): Promise<boolean> {
		const moved: MoveReport['items'] = [];
		const ok = await this.#run(items, async (file) => {
			const from = file.parentId;
			await this.#api.updateFile(file.id, { parentId: target.id });
			if (from && from !== target.id) moved.push({ file, from });
		});
		await this.#report({ target, items: moved });
		return ok;
	}

	/** Moves back what the last move moved, each item to the folder it came from; out of the trash too. */
	async undoMove(): Promise<boolean> {
		const report = this.moved;
		if (!report) return false;
		const items = report.items.map(({ file, from }) => ({ name: file.name, id: file.id, from }));
		const ok = await this.#run(items, (item) =>
			report.target ? this.#api.updateFile(item.id, { parentId: item.from }) : this.#api.restoreFile(item.id)
		);
		await this.#refreshTreeAfter(report);
		return ok;
	}

	copyItems(items: DriveFile[], target: FolderTarget): Promise<boolean> {
		return this.#run(items, (item) => this.#api.copyFile(item.id, { parentId: target.id }));
	}

	/** Moves the items to the trash and reports the ones that went there in `moved`. */
	async trashItems(items: DriveFile[]): Promise<boolean> {
		const trashed: MoveReport['items'] = [];
		const openFolder = this.#host.folder?.id ?? '';
		const ok = await this.#run(items, async (file) => {
			await this.#api.trashFile(file.id);
			trashed.push({ file, from: file.parentId ?? openFolder });
		});
		await this.#report({ target: null, items: trashed });
		return ok;
	}

	moveSelected(target: FolderTarget): Promise<boolean> {
		return this.#onSelection((items) => this.moveItems(items, target));
	}

	copySelected(target: FolderTarget): Promise<boolean> {
		return this.#onSelection((items) => this.copyItems(items, target));
	}

	trashSelected(): Promise<boolean> {
		return this.#onSelection((items) => this.trashItems(items));
	}

	dismissMoved(): void {
		this.#moves.last = null;
	}

	dismissFailures(): void {
		this.failures = [];
	}

	async #onSelection(operation: (items: DriveFile[]) => Promise<boolean>): Promise<boolean> {
		const ok = await operation(this.#host.selectedItems);
		if (ok) this.#host.selection.clear();
		return ok;
	}

	async #reload(treeFolders: readonly string[]): Promise<void> {
		await this.#host.refresh();
		await this.#host.refreshTree(treeFolders);
	}

	/** Keeps a move that moved something, so it can be undone. */
	async #report(move: MoveReport): Promise<void> {
		await this.#refreshTreeAfter(move);
		if (move.items.length > 0) this.#moves.last = move;
	}

	/** The tree shows folders only, so a move of files leaves it as it is. */
	async #refreshTreeAfter({ target, items }: MoveReport): Promise<void> {
		if (!items.some(({ file }) => isFolder(file))) return;
		await this.#host.refreshTree([...(target ? [target.id] : []), ...items.map(({ from }) => from)]);
	}

	/** Resolves to true when every item succeeded. */
	async #run<T extends { name: string }>(items: T[], operation: (item: T) => Promise<unknown>): Promise<boolean> {
		if (items.length === 0) return false;
		this.dismissMoved();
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
