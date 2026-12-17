import type { ChangeBatch, ChangeSource } from '$lib/models/changes/ChangeFeed';
import type { DriveApi } from '$lib/models/drive/DriveApi';
import type { Drive, DriveFile } from '$lib/models/drive/types';
import { ApiError } from '$lib/models/problem';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { forEachItem, type OperationFailure } from './driveBatch';
import { DriveSelection } from './DriveSelection.svelte';

/**
 * A drive's trash: restore selected items (to their folder, or to the drive root when that is
 * gone), and for drive managers permanent delete and empty trash.
 */
export class DriveTrashVM {
	drive = $state<Drive | null>(null);
	items = $state<DriveFile[]>([]);
	nextPageToken = $state<string | undefined>(undefined);
	notFound = $state(false);
	failures = $state<OperationFailure[]>([]);
	busy = $state(false);
	/** Items the last "Empty trash" left, because the organization's retention rules keep them. */
	kept = $state(0);

	readonly selection = new DriveSelection();
	readonly errors: ErrorPresenterVM;
	readonly #api: DriveApi;

	constructor(api: DriveApi, timers?: Timers) {
		this.#api = api;
		this.errors = new ErrorPresenterVM(timers);
	}

	/** Only managers may delete for good; the server enforces it too (403). */
	get canDeletePermanently(): boolean {
		return this.drive?.access === 'manage';
	}

	get selectedItems(): DriveFile[] {
		return this.selection.pick(this.items);
	}

	async open(driveId: string): Promise<void> {
		if (driveId !== this.drive?.id) this.kept = 0;
		await this.errors.run(async () => {
			try {
				const drive = await this.#api.getDrive(driveId);
				const page = await this.#api.listTrash(driveId);
				this.drive = drive;
				this.items = page.items;
				this.nextPageToken = page.nextPageToken;
				this.notFound = false;
				this.selection.retain(page.items.map((item) => item.id));
			} catch (error) {
				if (!(error instanceof ApiError && error.status === 404)) throw error;
				this.notFound = true;
				this.drive = null;
				this.items = [];
			}
		});
	}

	async loadMore(): Promise<void> {
		const drive = this.drive;
		const pageToken = this.nextPageToken;
		if (!drive || !pageToken) return;
		const page = await this.errors.run(() => this.#api.listTrash(drive.id, pageToken));
		if (!page) return;
		this.items = [...this.items, ...page.items];
		this.nextPageToken = page.nextPageToken;
	}

	restoreSelected(): Promise<void> {
		return this.#runOnSelection((item) => this.#api.restoreFile(item.id));
	}

	deleteSelected(): Promise<void> {
		if (!this.canDeletePermanently) return Promise.resolve();
		return this.#runOnSelection((item) => this.#api.deleteFile(item.id));
	}

	async emptyTrash(): Promise<void> {
		const drive = this.drive;
		if (!drive || !this.canDeletePermanently) return;
		this.kept = 0;
		this.failures = [];
		const emptied = await this.errors.run(() => this.#api.emptyTrash(drive.id));
		if (!emptied) return;
		await this.open(drive.id);
		this.kept = emptied.kept;
	}

	dismissKept(): void {
		this.kept = 0;
	}

	dismissFailures(): void {
		this.failures = [];
	}

	/** Reloads on change-feed batches from `source` until the returned function is called. */
	follow(source: ChangeSource): () => void {
		return source.subscribe((batch) => this.onChanges(batch));
	}

	onChanges(batch: ChangeBatch): void {
		const driveId = this.drive?.id;
		if (driveId && (batch.resync || batch.changes.some((change) => change.driveId === driveId))) {
			void this.open(driveId);
		}
	}

	async #runOnSelection(operation: (item: DriveFile) => Promise<unknown>): Promise<void> {
		const drive = this.drive;
		const items = this.selectedItems;
		if (!drive || items.length === 0) return;
		this.busy = true;
		this.kept = 0;
		try {
			this.failures = await forEachItem(items, operation);
			this.selection.clear();
			await this.open(drive.id);
		} finally {
			this.busy = false;
		}
	}
}
