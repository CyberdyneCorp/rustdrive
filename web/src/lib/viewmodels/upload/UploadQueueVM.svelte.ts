import { hookRejectionReason } from '$lib/models/upload/hookRejection';
import { quotaRefusal, type QuotaRefusal } from '$lib/models/usage/types';
import type { StoredUpload, UploadHandle, UploadService } from '$lib/models/upload/UploadService';
import { presentError, type PresentedError } from '../presentError';

/**
 * - `queued`: waiting for a free slot
 * - `interrupted`: left over from before a reload; choosing the same file again resumes it
 */
export type UploadStatus = 'queued' | 'uploading' | 'paused' | 'done' | 'failed' | 'cancelled' | 'interrupted';

const FINISHED: ReadonlySet<UploadStatus> = new Set(['done', 'cancelled']);

/** One row of the upload queue. */
export class UploadEntry {
	readonly id: number;
	readonly name: string;
	readonly size: number;
	readonly parentId: string;
	status = $state<UploadStatus>('queued');
	sent = $state(0);
	error = $state<PresentedError | null>(null);
	/** Why an upload hook refused the file, while the entry is `failed` because one did. */
	rejection = $state<string | null>(null);
	/** The storage limit that refused the file, while the entry is `failed` because of it. */
	quota = $state<QuotaRefusal | null>(null);
	file: File | null;
	handle: UploadHandle | null = null;
	stored: StoredUpload | null = null;

	constructor(id: number, name: string, size: number, parentId: string, file: File | null) {
		this.id = id;
		this.name = name;
		this.size = size;
		this.parentId = parentId;
		this.file = file;
	}

	/** Whole percent, 0-100. */
	get percent(): number {
		return this.size === 0 ? (this.status === 'done' ? 100 : 0) : Math.floor((this.sent / this.size) * 100);
	}
}

export type UploadedListener = (parentId: string) => void;

/**
 * The upload queue: per-file progress, pause, resume and cancel. Uploads run a few at a time.
 * A file refused for a storage limit (507 `quota_exceeded`) is marked failed with the refusal and
 * is not retried: only the user's Resume sends it again.
 * After a reload, `restore()` lists the unfinished uploads this tab remembers; adding the same
 * file to the same folder again resumes it from the server's offset. One queue lives for the whole
 * page, so uploads continue while the user browses other folders.
 */
export class UploadQueueVM {
	entries = $state<UploadEntry[]>([]);

	readonly #service: UploadService;
	readonly #maxActive: number;
	#uploaded: UploadedListener[] = [];
	#next = 1;

	/** `maxActive`: uploads that run at the same time. */
	constructor(service: UploadService, maxActive = 3) {
		this.#service = service;
		this.#maxActive = maxActive;
	}

	/** Calls `listener` with the folder of each finished upload; returns the unsubscribe function. */
	onUploaded(listener: UploadedListener): () => void {
		this.#uploaded.push(listener);
		return () => {
			this.#uploaded = this.#uploaded.filter((l) => l !== listener);
		};
	}

	/** Lists the uploads left unfinished before a reload. */
	async restore(): Promise<void> {
		const stored = await this.#service.stored().catch(() => []);
		for (const upload of stored) {
			if (this.entries.some((entry) => entry.stored?.key === upload.key)) continue;
			const entry = new UploadEntry(this.#next++, upload.name, upload.size, upload.parentId, null);
			entry.status = 'interrupted';
			entry.stored = upload;
			this.entries.push(entry);
		}
	}

	/** Queues files for upload into `parentId`. */
	add(files: Iterable<File>, parentId: string): void {
		for (const file of files) {
			const interrupted = this.entries.find((entry) => matches(entry, file, parentId));
			const entry = interrupted ?? new UploadEntry(this.#next++, file.name, file.size, parentId, file);
			entry.file = file;
			entry.status = 'queued';
			if (!interrupted) this.entries.push(entry);
		}
		this.#pump();
	}

	async pause(entry: UploadEntry): Promise<void> {
		if (entry.status === 'queued') {
			entry.status = 'paused';
			return;
		}
		if (entry.status !== 'uploading' || !entry.handle) return;
		entry.status = 'paused';
		await entry.handle.pause();
		this.#pump();
	}

	/** Continues a paused or failed upload; it waits for a free slot like a new one. */
	resume(entry: UploadEntry): void {
		if (entry.status !== 'paused' && entry.status !== 'failed') return;
		entry.status = 'queued';
		entry.error = null;
		entry.rejection = null;
		entry.quota = null;
		this.#pump();
	}

	async cancel(entry: UploadEntry): Promise<void> {
		if (FINISHED.has(entry.status)) return;
		const wasActive = entry.status === 'uploading';
		entry.status = 'cancelled';
		entry.rejection = null;
		entry.quota = null;
		try {
			if (entry.handle) await entry.handle.cancel();
			else if (entry.stored) await this.#service.discard(entry.stored);
		} catch (error) {
			entry.error = presentError(error);
		}
		if (wasActive) this.#pump();
	}

	/** Removes finished and cancelled rows. */
	clearFinished(): void {
		this.entries = this.entries.filter((entry) => !FINISHED.has(entry.status));
	}

	#pump(): void {
		let active = this.entries.filter((entry) => entry.status === 'uploading').length;
		for (const entry of this.entries) {
			if (active >= this.#maxActive) return;
			if (entry.status !== 'queued' || !entry.file) continue;
			this.#start(entry, entry.file);
			active += 1;
		}
	}

	#start(entry: UploadEntry, file: File): void {
		entry.status = 'uploading';
		if (entry.handle) {
			entry.handle.resume();
			return;
		}
		entry.handle = this.#service.start(file, { parentId: entry.parentId }, {
			onProgress: (sent) => {
				entry.sent = sent;
			},
			onSuccess: () => this.#finish(entry, 'done', null),
			onError: (error) => this.#finish(entry, 'failed', error)
		});
	}

	#finish(entry: UploadEntry, status: 'done' | 'failed', error: unknown): void {
		if (entry.status !== 'uploading') return;
		entry.status = status;
		entry.error = error === null ? null : presentError(error);
		entry.rejection = hookRejectionReason(error);
		entry.quota = quotaRefusal(error);
		if (status === 'done') {
			entry.sent = entry.size;
			for (const listener of this.#uploaded) listener(entry.parentId);
		}
		this.#pump();
	}
}

function matches(entry: UploadEntry, file: File, parentId: string): boolean {
	return entry.status === 'interrupted' && entry.name === file.name && entry.size === file.size && entry.parentId === parentId;
}
