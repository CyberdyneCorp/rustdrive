import type { DriveApi } from '$lib/models/drive/DriveApi';
import type { Drive } from '$lib/models/drive/types';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';

/** The drives the user can open: their personal drive and the shared drives they belong to. */
export class DriveListVM {
	drives = $state<Drive[]>([]);
	nextPageToken = $state<string | undefined>(undefined);
	loaded = $state(false);
	readonly errors: ErrorPresenterVM;
	readonly #api: Pick<DriveApi, 'listDrives'>;

	constructor(api: Pick<DriveApi, 'listDrives'>, timers?: Timers) {
		this.#api = api;
		this.errors = new ErrorPresenterVM(timers);
	}

	async open(): Promise<void> {
		const page = await this.errors.run(() => this.#api.listDrives());
		if (!page) return;
		this.drives = page.items;
		this.nextPageToken = page.nextPageToken;
		this.loaded = true;
	}

	async loadMore(): Promise<void> {
		const pageToken = this.nextPageToken;
		if (!pageToken) return;
		const page = await this.errors.run(() => this.#api.listDrives(pageToken));
		if (!page) return;
		this.drives = [...this.drives, ...page.items];
		this.nextPageToken = page.nextPageToken;
	}
}
