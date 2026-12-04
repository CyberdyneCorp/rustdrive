import type { ChangeBatch, ChangeSource } from '$lib/models/changes/ChangeFeed';
import { loadAncestors } from '$lib/models/drive/ancestors';
import type { DriveApi } from '$lib/models/drive/DriveApi';
import type { Drive, DriveFile, OrderBy, Page, SortOrder } from '$lib/models/drive/types';
import { ApiError } from '$lib/models/problem';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { DriveFolderTreeVM } from './DriveFolderTreeVM.svelte';
import { DriveSelection } from './DriveSelection.svelte';

export type Layout = 'list' | 'grid';

interface OpenFolder {
	drive: Drive;
	folder: DriveFile;
	breadcrumbs: DriveFile[];
	page: Page<DriveFile>;
}

/** The link pointed at something that is not a live folder of that drive. */
class NotAFolder extends Error {}

function isNotFound(error: unknown): boolean {
	return error instanceof NotAFolder || (error instanceof ApiError && error.status === 404);
}

/**
 * One drive folder on screen: the folder's items (list or grid, sorted by the server, paged),
 * its breadcrumbs, the drive's folder tree and the selection. A folder the user cannot read
 * shows as not found, as the API answers 404 for it (A15).
 */
export class DriveBrowserVM {
	drive = $state<Drive | null>(null);
	folder = $state<DriveFile | null>(null);
	/** From the drive root down to the open folder. */
	breadcrumbs = $state<DriveFile[]>([]);
	items = $state<DriveFile[]>([]);
	nextPageToken = $state<string | undefined>(undefined);
	sort = $state<SortOrder>({ orderBy: 'name', descending: false });
	layout = $state<Layout>('list');
	notFound = $state(false);

	readonly selection = new DriveSelection();
	readonly errors: ErrorPresenterVM;
	readonly tree: DriveFolderTreeVM;

	readonly #api: DriveApi;
	/** Counts opens, so the answer of a superseded one is dropped. */
	#generation = 0;

	constructor(api: DriveApi, timers?: Timers) {
		this.#api = api;
		this.errors = new ErrorPresenterVM(timers);
		this.tree = new DriveFolderTreeVM(api, this.errors);
	}

	get selectedItems(): DriveFile[] {
		return this.selection.pick(this.items);
	}

	/** Opens a folder of a drive, or the drive's root folder. Called on every navigation. */
	async open(driveId: string, folderId?: string): Promise<void> {
		const generation = ++this.#generation;
		const opened = await this.errors.run(() => this.#load(driveId, folderId));
		if (generation !== this.#generation || opened === undefined) return;
		if (opened === null) {
			this.#showNotFound();
			return;
		}
		this.#show(opened);
		await this.tree.reveal(opened.breadcrumbs);
	}

	/** Reloads the open folder (first page), e.g. after an operation or a change elsewhere. */
	async refresh(): Promise<void> {
		if (!this.drive || !this.folder) return;
		const folderId = this.folder.id;
		await this.open(this.drive.id, folderId);
		await this.tree.invalidate(folderId);
	}

	async loadMore(): Promise<void> {
		const folder = this.folder;
		const pageToken = this.nextPageToken;
		if (!folder || !pageToken) return;
		const generation = this.#generation;
		const page = await this.errors.run(() => this.#list(folder.id, pageToken));
		if (!page || generation !== this.#generation) return;
		this.items = [...this.items, ...page.items];
		this.nextPageToken = page.nextPageToken;
	}

	/** Sorts by `orderBy`; choosing the current order again reverses it. */
	async sortBy(orderBy: OrderBy): Promise<void> {
		const descending = this.sort.orderBy === orderBy ? !this.sort.descending : false;
		this.sort = { orderBy, descending };
		await this.refresh();
	}

	setLayout(layout: Layout): void {
		this.layout = layout;
	}

	/** Reloads on change-feed batches from `source` until the returned function is called. */
	follow(source: ChangeSource): () => void {
		return source.subscribe((batch) => this.onChanges(batch));
	}

	/** Change-feed batches: reload when something in this drive changed. */
	onChanges(batch: ChangeBatch): void {
		const driveId = this.drive?.id;
		if (!driveId) return;
		if (batch.resync || batch.changes.some((change) => change.driveId === driveId)) void this.refresh();
	}

	async #load(driveId: string, folderId: string | undefined): Promise<OpenFolder | null> {
		try {
			const drive = await this.#api.getDrive(driveId);
			const folder = await this.#api.getFile(folderId ?? drive.rootId);
			if (folder.kind !== 'folder' || folder.driveId !== drive.id || folder.trashed) throw new NotAFolder();
			const [breadcrumbs, page] = await Promise.all([loadAncestors(this.#api, folder), this.#list(folder.id)]);
			return { drive, folder, breadcrumbs, page };
		} catch (error) {
			if (isNotFound(error)) return null;
			throw error;
		}
	}

	#list(folderId: string, pageToken?: string): Promise<Page<DriveFile>> {
		return this.#api.listChildren(folderId, { ...this.sort, pageToken });
	}

	#show({ drive, folder, breadcrumbs, page }: OpenFolder): void {
		if (this.folder?.id !== folder.id) this.selection.clear();
		this.notFound = false;
		this.drive = drive;
		this.folder = folder;
		this.breadcrumbs = breadcrumbs;
		this.items = page.items;
		this.nextPageToken = page.nextPageToken;
		this.selection.retain(page.items.map((item) => item.id));
	}

	#showNotFound(): void {
		this.notFound = true;
		this.drive = null;
		this.folder = null;
		this.breadcrumbs = [];
		this.items = [];
		this.nextPageToken = undefined;
		this.selection.clear();
	}
}
