import type { PublicFileRequest, UploadReceipt } from '$lib/api/public';
import { ApiError } from '$lib/models/problem';
import { checkLimits, type LimitViolation, type SessionTotals } from '$lib/models/sharing/fileRequestLimits';
import type { FileRequestUploads } from '$lib/models/sharing/fileRequestUploads';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { presentError } from '../presentError';

/** The signed-in side of the page, loaded only for a request that requires sign-in. */
export interface UploadSession {
	signedIn: boolean;
	/** The same calls, with the user's bearer token. */
	uploads: FileRequestUploads;
	/** Sends the visitor to sign in and back to this page. */
	startSignIn(): Promise<void>;
}

export interface PublicUploadDeps {
	anonymous: FileRequestUploads;
	session: () => Promise<UploadSession>;
	timers?: Timers;
}

export type UploadStatus = 'queued' | 'uploading' | 'done' | 'failed' | 'rejected';

export interface UploadItem {
	id: number;
	name: string;
	size: number;
	status: UploadStatus;
	/** Why the file was refused before upload. */
	violation?: LimitViolation;
	/** Why the upload failed; it can be retried. */
	failure?: string;
	receipt?: UploadReceipt;
}

/** Counted against the request's limits: everything not refused or failed. */
const COUNTED: ReadonlySet<UploadStatus> = new Set(['queued', 'uploading', 'done']);

function isUnauthenticated(error: unknown): boolean {
	return error instanceof ApiError && error.status === 401;
}

/**
 * The page behind `/r/{token}`: the request's title, instructions and limits, and the visitor's
 * own uploads of this session with their receipts (never the folder's contents). Files are checked
 * against the request's limits before upload, then sent one at a time, each as one request; a
 * failed upload can be retried and is re-sent whole. A request that requires sign-in answers 401
 * to an anonymous visitor: the page then loads the signed-in services and either uploads with the
 * user's token or starts the sign-in flow, which comes back here.
 */
export class PublicUploadVM {
	request = $state<PublicFileRequest | null>(null);
	signedIn = $state(false);
	/** The sign-in flow was started; the page is about to navigate away. */
	signingIn = $state(false);
	/** An anonymous uploader's name, shown to the request's owner as unverified. */
	uploaderName = $state('');
	/** Files were added before an anonymous uploader gave a name. */
	nameMissing = $state(false);
	items = $state<UploadItem[]>([]);
	readonly errors: ErrorPresenterVM;
	readonly #deps: PublicUploadDeps;
	/** The bytes of queued and failed uploads, by item ID; plain, not state. */
	readonly #files: Record<number, Blob> = {};
	#uploads: FileRequestUploads;
	#token = '';
	#next = 1;
	#pumping = false;

	constructor(deps: PublicUploadDeps) {
		this.#deps = deps;
		this.#uploads = deps.anonymous;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	get ready(): boolean {
		return this.request !== null || this.signingIn;
	}

	get receipts(): UploadItem[] {
		return this.items.filter((item) => item.status === 'done');
	}

	async open(token: string): Promise<void> {
		this.#token = token;
		await this.errors.run(async () => {
			try {
				this.request = await this.#uploads.open(token);
			} catch (error) {
				if (!isUnauthenticated(error) || this.signedIn) throw error;
				await this.#openSignedIn();
			}
		});
	}

	/** Checks each file against the limits, queues the ones that pass and starts uploading. */
	add(files: File[]): void {
		const request = this.request;
		if (!request || files.length === 0) return;
		this.nameMissing = !this.signedIn && this.uploaderName.trim() === '';
		if (this.nameMissing) return;
		for (const file of files) this.#queue(request, file);
		void this.#pump();
	}

	/**
	 * Sends a failed upload again, whole. A failed file does not count against the limits, so other
	 * files may have used them up meanwhile: it is checked again first, and refused if it no longer fits.
	 */
	retry(item: UploadItem): void {
		const request = this.request;
		const body = this.#files[item.id];
		if (!request || !body || item.status !== 'failed') return;
		const violation = checkLimits(request, { name: item.name, size: item.size, type: body.type }, this.#totals());
		if (violation) {
			delete this.#files[item.id];
			this.#set(item.id, { status: 'rejected', violation, failure: undefined });
			return;
		}
		this.#set(item.id, { status: 'queued', failure: undefined });
		void this.#pump();
	}

	async #openSignedIn(): Promise<void> {
		const session = await this.#deps.session();
		if (!session.signedIn) {
			this.signingIn = true;
			await session.startSignIn();
			return;
		}
		this.signedIn = true;
		this.#uploads = session.uploads;
		this.request = await this.#uploads.open(this.#token);
	}

	#queue(request: PublicFileRequest, file: File): void {
		const id = this.#next++;
		const violation = checkLimits(request, file, this.#totals()) ?? undefined;
		this.items.push({ id, name: file.name, size: file.size, status: violation ? 'rejected' : 'queued', violation });
		if (!violation) this.#files[id] = file;
	}

	#totals(): SessionTotals {
		const counted = this.items.filter((item) => COUNTED.has(item.status));
		return { files: counted.length, bytes: counted.reduce((sum, item) => sum + item.size, 0) };
	}

	/** Uploads the queue one file at a time; a second call while it runs does nothing. */
	async #pump(): Promise<void> {
		if (this.#pumping) return;
		this.#pumping = true;
		try {
			let next = this.items.find((item) => item.status === 'queued');
			while (next) {
				await this.#send(next.id, next.name);
				next = this.items.find((item) => item.status === 'queued');
			}
		} finally {
			this.#pumping = false;
		}
	}

	async #send(id: number, name: string): Promise<void> {
		const body = this.#files[id]!;
		this.#set(id, { status: 'uploading' });
		const uploaderName = this.signedIn ? undefined : this.uploaderName.trim();
		try {
			const receipt = await this.#uploads.upload(this.#token, { name, uploaderName }, body);
			delete this.#files[id];
			this.#set(id, { status: 'done', receipt });
		} catch (error) {
			this.#set(id, { status: 'failed', failure: presentError(error).title });
		}
	}

	#set(id: number, patch: Partial<UploadItem>): void {
		this.items = this.items.map((item) => (item.id === id ? { ...item, ...patch } : item));
	}
}
