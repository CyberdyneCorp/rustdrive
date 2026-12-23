import type { DriveFile, FolderTarget } from '$lib/models/drive/types';
import type { PickedFile } from '$lib/models/upload/pickedFile';
import { browserTimers, type Timers } from '../ErrorPresenterVM.svelte';
import type { UploadQueueVM } from '../upload/UploadQueueVM.svelte';
import type { DriveFolderTreeVM, FolderNode } from './DriveFolderTreeVM.svelte';
import type { DriveOperationsVM } from './DriveOperationsVM.svelte';
import type { DriveSelection } from './DriveSelection.svelte';

/** The type a drag of items carries. It says nothing about them: other pages can read it. */
export const ITEMS_TYPE = 'application/x-rustdrive-items';
/** The type browsers give a drag of files from the desktop. */
const FILES_TYPE = 'Files';
/** How long a drag rests on a closed tree folder before it opens. */
export const OPEN_DELAY_MS = 700;

export type DragKind = 'items' | 'files';

/** The drag's `dataTransfer.types`, all a page may read before the drop. */
export type DragTypes = readonly string[];

/** The parts of the drive browser a drag needs. */
export interface DragHost {
	readonly canWrite: boolean;
	readonly selection: DriveSelection;
	readonly selectedItems: DriveFile[];
	readonly tree: DriveFolderTreeVM;
}

function kindOf(types: DragTypes): DragKind | null {
	if (types.includes(ITEMS_TYPE)) return 'items';
	return types.includes(FILES_TYPE) ? 'files' : null;
}

/**
 * Dragging in the drive browser: which items are dragged, which folder takes them, and what a
 * drop does. The browser hides a drag's content until the drop, so the items are kept here.
 */
export class DriveDragVM {
	readonly #host: DragHost;
	readonly #ops: Pick<DriveOperationsVM, 'busy' | 'moveItems' | 'upload'>;
	readonly #queue: Pick<UploadQueueVM, 'add'>;
	readonly #timers: Timers;
	#items: DriveFile[] = [];
	/** The closed tree folder the drag rests on, and the timer that opens it. */
	#resting: { node: FolderNode; timer: unknown } | null = null;

	constructor(
		host: DragHost,
		ops: Pick<DriveOperationsVM, 'busy' | 'moveItems' | 'upload'>,
		queue: Pick<UploadQueueVM, 'add'>,
		timers: Timers = browserTimers
	) {
		this.#host = host;
		this.#ops = ops;
		this.#queue = queue;
		this.#timers = timers;
	}

	get canDrag(): boolean {
		return this.#host.canWrite;
	}

	/** Starts dragging `file`, or the whole selection when it is selected; returns what is dragged. */
	start(file: DriveFile): DriveFile[] {
		if (!this.canDrag) this.#items = [];
		else this.#items = this.#host.selection.has(file.id) ? this.#host.selectedItems : [file];
		return this.#items;
	}

	/** The drag is over, dropped or not. */
	end(): void {
		this.#items = [];
		this.leave();
	}

	/** What dropping on `folder` would bring there, or null when it would do nothing. */
	accepts(folder: Pick<FolderTarget, 'id'>, types: DragTypes): DragKind | null {
		const kind = kindOf(types);
		return kind === 'items' && !this.#takesItems(folder.id) ? null : kind;
	}

	async dropItems(folder: FolderTarget): Promise<void> {
		const items = this.#items;
		this.end();
		await this.#ops.moveItems(items, folder);
	}

	async dropFiles(folder: FolderTarget, picked: Promise<PickedFile[]>): Promise<void> {
		this.end();
		await this.#ops.upload(picked, this.#queue, folder);
	}

	/** A drag is over a tree folder; called again and again while it stays there. */
	hover(node: FolderNode, types: DragTypes): void {
		if (this.#resting?.node === node) return;
		this.leave();
		if (node.expanded || !kindOf(types)) return;
		const timer = this.#timers.setTimeout(() => void this.#host.tree.expand(node), OPEN_DELAY_MS);
		this.#resting = { node, timer };
	}

	/** The drag left the tree folder. */
	leave(): void {
		if (this.#resting) this.#timers.clearTimeout(this.#resting.timer);
		this.#resting = null;
	}

	/** The server refuses a folder below a dragged one too; the tree only knows what it loaded. */
	#takesItems(folderId: string): boolean {
		if (this.#items.length === 0 || this.#ops.busy) return false;
		if (this.#items.every((item) => item.parentId === folderId)) return false;
		return !this.#items.some((item) => item.id === folderId || this.#host.tree.isBelow(folderId, item.id));
	}
}
