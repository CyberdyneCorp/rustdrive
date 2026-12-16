import type { ChangeBatch, ChangeSource } from '$lib/models/changes/ChangeFeed';
import type { DriveApi } from '$lib/models/drive/DriveApi';
import type { Downloader } from '$lib/models/drive/download';
import type { DriveFile } from '$lib/models/drive/types';
import { ApiError } from '$lib/models/problem';
import type { Version, VersionPatch, VersionsApi } from '$lib/models/versions/VersionsApi';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';

export interface VersionHistoryDeps {
	versions: VersionsApi;
	files: Pick<DriveApi, 'getFile'>;
	downloader: Downloader;
	/** Called after a restore or delete changed the file, so the folder view can reload. */
	onFileChanged?: (file: DriveFile) => void;
	timers?: Timers;
}

/** A file's versions, newest first: download, label, keep forever, restore, delete. */
export class VersionHistoryVM {
	file = $state<DriveFile | null>(null);
	versions = $state<Version[]>([]);
	nextPageToken = $state<string | undefined>(undefined);
	notFound = $state(false);
	readonly errors: ErrorPresenterVM;
	readonly #deps: VersionHistoryDeps;

	constructor(deps: VersionHistoryDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	async open(fileId: string): Promise<void> {
		await this.errors.run(async () => {
			try {
				const [file, page] = await Promise.all([
					this.#deps.files.getFile(fileId),
					this.#deps.versions.listVersions(fileId)
				]);
				this.file = file;
				this.versions = page.items;
				this.nextPageToken = page.nextPageToken;
				this.notFound = false;
			} catch (error) {
				if (!(error instanceof ApiError && error.status === 404)) throw error;
				this.notFound = true;
				this.file = null;
				this.versions = [];
			}
		});
	}

	async loadMore(): Promise<void> {
		const file = this.file;
		const pageToken = this.nextPageToken;
		if (!file || !pageToken) return;
		const page = await this.errors.run(() => this.#deps.versions.listVersions(file.id, pageToken));
		if (!page) return;
		this.versions = [...this.versions, ...page.items];
		this.nextPageToken = page.nextPageToken;
	}

	async download(version: Version): Promise<void> {
		const file = this.file;
		if (!file) return;
		await this.errors.run(() => this.#deps.downloader.download(file.id, file.name, version.id));
	}

	/** An empty label clears it. */
	setLabel(version: Version, label: string): Promise<void> {
		return this.#update(version, { label: label.trim() });
	}

	setKeepForever(version: Version, keepForever: boolean): Promise<void> {
		return this.#update(version, { keepForever });
	}

	/** Makes the version's content the file's new current version. */
	async restore(version: Version): Promise<void> {
		await this.#changeFile(() => this.#deps.versions.restoreVersion(version.fileId, version.id));
	}

	/**
	 * The server refuses to delete the current version, and one the organization's retention rules
	 * keep (409); the error panel shows why.
	 */
	async remove(version: Version): Promise<void> {
		await this.#changeFile(() => this.#deps.versions.deleteVersion(version.fileId, version.id));
	}

	/** Reloads on change-feed batches from `source` until the returned function is called. */
	follow(source: ChangeSource): () => void {
		return source.subscribe((batch) => this.onChanges(batch));
	}

	/** Change-feed batches: reload when this file changed. */
	onChanges(batch: ChangeBatch): void {
		const fileId = this.file?.id;
		if (fileId && (batch.resync || batch.changes.some((change) => change.fileId === fileId))) {
			void this.open(fileId);
		}
	}

	async #update(version: Version, patch: VersionPatch): Promise<void> {
		const updated = await this.errors.run(() =>
			this.#deps.versions.updateVersion(version.fileId, version.id, patch)
		);
		if (!updated) return;
		this.versions = this.versions.map((v) => (v.id === updated.id ? updated : v));
	}

	async #changeFile(action: () => Promise<unknown>): Promise<void> {
		const file = this.file;
		if (!file) return;
		const done = await this.errors.run(async () => {
			await action();
			return true;
		});
		if (!done) return;
		await this.open(file.id);
		if (this.file) this.#deps.onFileChanged?.(this.file);
	}
}
