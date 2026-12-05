import type { ChangeBatch, ChangeSource } from '$lib/models/changes/ChangeFeed';
import type { Downloader } from '$lib/models/drive/download';
import type { SharedItem, SharingApi } from '$lib/models/sharing/SharingApi';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';

export interface SharedWithMeDeps {
	sharing: Pick<SharingApi, 'listSharedWithMe'>;
	downloader: Downloader;
	timers?: Timers;
}

/** Feed events that can add or remove an entry of the list. */
const SHARING_EVENT = /^permission\./;

/**
 * "Shared with me": what other users shared with the caller, directly, through a group or the
 * organization, newest first. Follows the change feed: a `permission.*` event, a change to a
 * listed node or a resync reloads as many pages as are shown, so a new share appears and a
 * revoked one disappears without a reload. Only the latest load is applied: an older response
 * that arrives after a newer one is dropped.
 */
export class SharedWithMeVM {
	items = $state<SharedItem[]>([]);
	nextPageToken = $state<string | undefined>(undefined);
	/** Group and organization shares were cut at the server's candidate bound. */
	truncated = $state(false);
	loaded = $state(false);
	readonly errors: ErrorPresenterVM;
	readonly #deps: SharedWithMeDeps;
	/** Pages shown; a reload fetches as many. */
	#pages = 1;
	/** Counts loads; a response is applied only if no load started after it. */
	#generation = 0;

	constructor(deps: SharedWithMeDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	async open(): Promise<void> {
		await this.#reload(1);
	}

	async loadMore(): Promise<void> {
		const pageToken = this.nextPageToken;
		if (!pageToken) return;
		const generation = this.#generation;
		await this.#latest(generation, async () => {
			const page = await this.#deps.sharing.listSharedWithMe(pageToken);
			if (generation !== this.#generation) return;
			this.items = [...this.items, ...page.items];
			this.nextPageToken = page.nextPageToken;
			this.truncated = this.truncated || page.truncated;
			this.#pages += 1;
		});
	}

	async download(item: SharedItem): Promise<void> {
		await this.errors.run(() => this.#deps.downloader.download(item.file.id, item.file.name));
	}

	/** Reloads on change-feed batches from `source` until the returned function is called. */
	follow(source: ChangeSource): () => void {
		return source.subscribe((batch) => this.onChanges(batch));
	}

	onChanges(batch: ChangeBatch): void {
		if (this.#affects(batch)) void this.#reload(this.#pages);
	}

	/** Loads the first `pages` pages and shows them, unless a newer load started meanwhile. */
	async #reload(pages: number): Promise<void> {
		const generation = ++this.#generation;
		await this.#latest(generation, async () => {
			const items: SharedItem[] = [];
			let pageToken: string | undefined;
			let truncated = false;
			let loaded = 0;
			do {
				const page = await this.#deps.sharing.listSharedWithMe(pageToken);
				items.push(...page.items);
				pageToken = page.nextPageToken;
				truncated ||= page.truncated;
				loaded += 1;
			} while (pageToken && loaded < pages);
			if (generation !== this.#generation) return;
			this.items = items;
			this.nextPageToken = pageToken;
			this.truncated = truncated;
			this.#pages = loaded;
			this.loaded = true;
		});
	}

	/** Runs a load in the error presenter; the failure of a load that a newer one replaced is dropped. */
	async #latest(generation: number, load: () => Promise<void>): Promise<void> {
		await this.errors.run(async () => {
			try {
				await load();
			} catch (error) {
				if (generation === this.#generation) throw error;
			}
		});
	}

	#affects(batch: ChangeBatch): boolean {
		if (batch.resync) return true;
		const listed = (fileId: string | null | undefined) => !!fileId && this.items.some((item) => item.file.id === fileId);
		return batch.changes.some((change) => SHARING_EVENT.test(change.kind) || listed(change.fileId));
	}
}
