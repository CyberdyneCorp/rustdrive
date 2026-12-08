import type { ChangeBatch, ChangeSource } from '$lib/models/changes/ChangeFeed';
import { ApiError } from '$lib/models/problem';
import type { StorageApi } from '$lib/models/storage/StorageApi';
import { ARWEAVE_UPLOAD, PIN_IPFS, STORAGE_EVENT_KINDS, type FileStorage, type IpfsPin } from '$lib/models/storage/types';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import type { Clipboard } from '../share/shareSupport';
import { ArchiveDialogVM } from './ArchiveDialogVM.svelte';

export interface StorageStatusDeps {
	storage: StorageApi;
	/** The caller's product permissions (`GET /v1/me`). */
	permissions: () => Promise<readonly string[]>;
	clipboard: Clipboard;
	timers?: Timers;
}

/** Kinds that change what the panel shows: the C4 storage kinds and a new current version. */
const RELOAD_KINDS = new Set([...STORAGE_EVENT_KINDS, 'version.created']);
const LIVE_PIN_STATES = new Set(['pinning', 'pinned']);

/**
 * The storage panel of one file (web-publishing spec, decision C23): the RustFS copy, the IPFS
 * pins with their CIDs and remote state, and the Arweave archives with their item IDs, newest
 * first. The state reloads whenever the change feed names the file with a storage kind
 * (`ipfs.pinned`, `arweave.confirmed`, ...), so a pin that completes shows without a reload.
 *
 * Pin and unpin show only to holders of `drive.storage.pin_ipfs`, archive only to holders of
 * `drive.storage.arweave_upload`, and neither until the permissions are known (a failed lookup
 * keeps them hidden); the API still answers a direct attempt with 403.
 */
export class StorageStatusVM {
	fileId = $state<string | null>(null);
	storage = $state<FileStorage | null>(null);
	notFound = $state(false);
	canPin = $state(false);
	canArchive = $state(false);
	/** The open archive dialog, if any. */
	archive = $state<ArchiveDialogVM | null>(null);
	/** The CID last copied to the clipboard. */
	copied = $state<string | null>(null);
	/** A pin or unpin request is in flight. */
	writing = $state(false);
	readonly errors: ErrorPresenterVM;
	readonly #deps: StorageStatusDeps;
	#generation = 0;

	constructor(deps: StorageStatusDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	/** The current version's newest pin. */
	get currentPin(): IpfsPin | null {
		const storage = this.storage;
		return storage?.ipfs.find((pin) => pin.versionId === storage.versionId) ?? null;
	}

	get shredded(): boolean {
		return this.storage?.rustfs.shredded === true;
	}

	get showPin(): boolean {
		return this.canPin && this.storage !== null && !this.shredded && !this.#pinned;
	}

	get showUnpin(): boolean {
		return this.canPin && this.#pinned;
	}

	get showArchive(): boolean {
		return this.canArchive && this.storage !== null && !this.shredded;
	}

	get #pinned(): boolean {
		return LIVE_PIN_STATES.has(this.currentPin?.state ?? '');
	}

	async open(fileId: string): Promise<void> {
		const generation = ++this.#generation;
		this.fileId = fileId;
		this.storage = null;
		this.notFound = false;
		this.canPin = this.canArchive = false;
		this.archive = null;
		this.copied = null;
		await Promise.all([this.#loadPermissions(generation), this.errors.run(() => this.#load(fileId, generation))]);
	}

	/**
	 * Refreshes the state in the background (change feed, archive dialog). It stays out of the
	 * error presenter, so it neither clears nor replaces the error of the user's last action and
	 * leaves its busy flag alone; a failed refresh keeps the shown state until the next one.
	 */
	async reload(): Promise<void> {
		const fileId = this.fileId;
		if (fileId) await this.#load(fileId, this.#generation).catch(() => undefined);
	}

	async pin(): Promise<void> {
		await this.#write(this.showPin, (fileId) => this.#deps.storage.pin(fileId));
	}

	async unpin(): Promise<void> {
		await this.#write(this.showUnpin, (fileId) => this.#deps.storage.unpin(fileId));
	}

	async copy(cid: string): Promise<void> {
		await this.errors.run(async () => {
			await this.#deps.clipboard.writeText(cid);
			this.copied = cid;
		});
	}

	/** Opens the archive dialog, which asks the server for the estimate of a full archive. */
	async openArchive(): Promise<void> {
		const fileId = this.fileId;
		if (!fileId || !this.showArchive) return;
		const dialog = new ArchiveDialogVM({
			storage: this.#deps.storage,
			fileId,
			onArchived: () => void this.reload(),
			onRenewed: () => void this.reload(),
			timers: this.#deps.timers
		});
		this.archive = dialog;
		await dialog.open();
	}

	closeArchive(): void {
		this.archive = null;
	}

	/** Reloads on change-feed batches from `source` until the returned function is called. */
	follow(source: ChangeSource): () => void {
		return source.subscribe((batch) => this.onChanges(batch));
	}

	onChanges(batch: ChangeBatch): void {
		const fileId = this.fileId;
		if (!fileId) return;
		const changed = batch.changes.some((change) => change.fileId === fileId && RELOAD_KINDS.has(change.kind));
		if (batch.resync || changed) void this.reload();
	}

	async #write(allowed: boolean, action: (fileId: string) => Promise<unknown>): Promise<void> {
		const fileId = this.fileId;
		if (!fileId || !allowed || this.writing) return;
		const generation = this.#generation;
		this.writing = true;
		try {
			await this.errors.run(async () => {
				await action(fileId);
				await this.#load(fileId, generation);
			});
		} finally {
			this.writing = false;
		}
	}

	async #load(fileId: string, generation: number): Promise<void> {
		try {
			const storage = await this.#deps.storage.storage(fileId);
			if (generation !== this.#generation) return;
			this.storage = storage;
			this.notFound = false;
		} catch (error) {
			if (!(error instanceof ApiError && error.status === 404)) throw error;
			if (generation !== this.#generation) return;
			this.storage = null;
			this.notFound = true;
		}
	}

	async #loadPermissions(generation: number): Promise<void> {
		const permissions = await this.#deps.permissions().catch(() => [] as readonly string[]);
		if (generation !== this.#generation) return;
		this.canPin = permissions.includes(PIN_IPFS);
		this.canArchive = permissions.includes(ARWEAVE_UPLOAD);
	}
}
