import type { ChangeBatch, ChangeSource } from '$lib/models/changes/ChangeFeed';
import type { Change } from '$lib/models/changes/ChangesApi';
import { loadAncestors } from '$lib/models/drive/ancestors';
import type { DriveApi } from '$lib/models/drive/DriveApi';
import type { Drive, DriveFile, OrderBy, Page, SortOrder } from '$lib/models/drive/types';
import { ApiError } from '$lib/models/problem';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { DriveFolderTreeVM } from './DriveFolderTreeVM.svelte';
import { DriveSelection } from './DriveSelection.svelte';

export type Layout = 'list' | 'grid';

/** The pages of a folder listed so far, as one list. */
interface Listing {
	items: DriveFile[];
	nextPageToken?: string;
	pages: number;
}

interface OpenFolder {
	drive: Drive;
	folder: DriveFile;
	breadcrumbs: DriveFile[];
	listing: Listing;
}

/** The link pointed at something that is not a live folder of that drive. */
class NotAFolder extends Error {}

function isNotFound(error: unknown): boolean {
	return error instanceof NotAFolder || (error instanceof ApiError && error.status === 404);
}

/**
 * The part of a drive the caller cannot read as a whole that they can browse: a folder shared
 * with them, from its highest readable folder `top` down. It shows as a drive named after `top`
 * with read access (its kind is unknown and unused here); the API still decides every action on
 * the nodes in it.
 */
function sharedPart(driveId: string, top: DriveFile): Drive {
	return { id: driveId, name: top.name, kind: 'personal', rootId: top.id, access: 'read', createdAt: top.createdAt };
}

/**
 * One drive folder on screen: the folder's items with their labels (list or grid, sorted by the server, paged),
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
	/** Counts list reloads, so a superseded reload or "load more" is dropped. */
	#listGeneration = 0;
	/** How many pages of the open folder are listed; reloads fetch as many again. */
	#pages = 1;

	constructor(api: DriveApi, timers?: Timers) {
		this.#api = api;
		this.errors = new ErrorPresenterVM(timers);
		this.tree = new DriveFolderTreeVM(api, this.errors);
	}

	get selectedItems(): DriveFile[] {
		return this.selection.pick(this.items);
	}

	/** Whether the user may write in the whole drive. */
	get canWrite(): boolean {
		return this.drive?.access === 'write' || this.drive?.access === 'manage';
	}

	/** Opens a folder of a drive, or the drive's root folder. Called on every navigation. */
	async open(driveId: string, folderId?: string): Promise<void> {
		const generation = ++this.#generation;
		this.#listGeneration += 1;
		const opened = await this.errors.run(() => this.#load(driveId, folderId));
		if (generation !== this.#generation || opened === undefined) return;
		if (opened === null) {
			this.#showNotFound();
			return;
		}
		this.#show(opened);
		await this.tree.reveal(opened.breadcrumbs);
	}

	/**
	 * Reloads the open folder's items, as many pages as are listed, e.g. after an operation or a
	 * change elsewhere. Keeps the selected items that are still listed.
	 */
	async refresh(): Promise<void> {
		const folder = this.folder;
		if (!folder) return;
		const ticket = this.#listTicket(folder, ++this.#listGeneration);
		const listing = await this.errors.run(() => this.#listPages(folder.id, this.#pages));
		if (!listing || !ticket()) return;
		this.#showListing(listing);
		await this.tree.invalidate(folder.id);
	}

	/** Reloads the subfolders the tree shows for these folders. */
	async refreshTree(folderIds: readonly string[]): Promise<void> {
		const unique = folderIds.filter((id, index) => folderIds.indexOf(id) === index);
		for (const id of unique) await this.tree.invalidate(id);
	}

	/** Reloads the drive, the open folder and its breadcrumbs, then its items. */
	async reload(): Promise<void> {
		if (!this.drive || !this.folder) return;
		const folderId = this.folder.id;
		await this.open(this.drive.id, folderId);
		await this.tree.invalidate(folderId);
	}

	async loadMore(): Promise<void> {
		const folder = this.folder;
		const pageToken = this.nextPageToken;
		if (!folder || !pageToken) return;
		const ticket = this.#listTicket(folder, this.#listGeneration);
		const page = await this.errors.run(() => this.#list(folder.id, pageToken));
		if (!page || !ticket()) return;
		this.items = [...this.items, ...page.items];
		this.nextPageToken = page.nextPageToken;
		this.#pages += 1;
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

	/**
	 * Change-feed batches. A change to the open folder or one of its ancestors (rename, move,
	 * trash) reloads the breadcrumbs too; any other change in this drive reloads only the items.
	 */
	onChanges(batch: ChangeBatch): void {
		const driveId = this.drive?.id;
		if (!driveId) return;
		if (batch.resync || batch.changes.some((change) => this.#touchesPath(change))) void this.reload();
		else if (batch.changes.some((change) => change.driveId === driveId)) void this.refresh();
	}

	/** Whether a list answer for `folder` may still be shown: no open or newer reload since. */
	#listTicket(folder: DriveFile, listGeneration: number): () => boolean {
		const generation = this.#generation;
		return () =>
			generation === this.#generation &&
			listGeneration === this.#listGeneration &&
			this.folder?.id === folder.id;
	}

	#touchesPath(change: Change): boolean {
		return this.breadcrumbs.some((folder) => folder.id === change.fileId);
	}

	async #load(driveId: string, folderId: string | undefined): Promise<OpenFolder | null> {
		try {
			const drive = await this.#readableDrive(driveId);
			const id = folderId ?? drive?.rootId;
			if (!id) throw new NotAFolder();
			const folder = await this.#api.getFile(id);
			if (folder.kind !== 'folder' || folder.driveId !== driveId || folder.trashed) throw new NotAFolder();
			const pages = folder.id === this.folder?.id ? this.#pages : 1;
			const [breadcrumbs, listing] = await Promise.all([
				loadAncestors(this.#api, folder, drive === null),
				this.#listPages(folder.id, pages)
			]);
			return { drive: drive ?? sharedPart(driveId, breadcrumbs[0] ?? folder), folder, breadcrumbs, listing };
		} catch (error) {
			if (isNotFound(error)) return null;
			throw error;
		}
	}

	/** The drive, or `null` when the caller cannot read it (a folder in it may be shared with them). */
	async #readableDrive(driveId: string): Promise<Drive | null> {
		try {
			return await this.#api.getDrive(driveId);
		} catch (error) {
			if (isNotFound(error)) return null;
			throw error;
		}
	}

	/** Lists the first `pages` pages of a folder, fewer when it has fewer. */
	async #listPages(folderId: string, pages: number): Promise<Listing> {
		let page = await this.#list(folderId);
		const items = [...page.items];
		let listed = 1;
		while (page.nextPageToken && listed < pages) {
			page = await this.#list(folderId, page.nextPageToken);
			items.push(...page.items);
			listed += 1;
		}
		return { items, nextPageToken: page.nextPageToken, pages: listed };
	}

	#list(folderId: string, pageToken?: string): Promise<Page<DriveFile>> {
		return this.#api.listChildren(folderId, { ...this.sort, pageToken, withLabels: true });
	}

	#show({ drive, folder, breadcrumbs, listing }: OpenFolder): void {
		if (this.folder?.id !== folder.id) this.selection.clear();
		this.notFound = false;
		this.drive = drive;
		this.folder = folder;
		this.breadcrumbs = breadcrumbs;
		this.#showListing(listing);
	}

	#showListing({ items, nextPageToken, pages }: Listing): void {
		this.items = items;
		this.nextPageToken = nextPageToken;
		this.#pages = pages;
		this.selection.retain(items.map((item) => item.id));
	}

	#showNotFound(): void {
		this.notFound = true;
		this.drive = null;
		this.folder = null;
		this.breadcrumbs = [];
		this.items = [];
		this.nextPageToken = undefined;
		this.#pages = 1;
		this.selection.clear();
	}
}
