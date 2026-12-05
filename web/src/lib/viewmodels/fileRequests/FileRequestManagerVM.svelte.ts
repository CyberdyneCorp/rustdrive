import { expiresAfterDays } from '$lib/models/sharing/expiry';
import type { CreateFileRequest, FileRequest, FileRequestsApi } from '$lib/models/sharing/FileRequestsApi';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { absoluteUrl, type Clipboard } from '../share/shareSupport';

/** The request form. Empty optional numbers are `null`; sizes are in MiB. */
export interface FileRequestDraft {
	title: string;
	instructions: string;
	maxFileMegabytes: number | null;
	maxFiles: number | null;
	maxTotalMegabytes: number | null;
	/** Comma- or space-separated MIME types, such as `application/pdf, image/*`; empty allows any. */
	allowedTypes: string;
	requireSignIn: boolean;
	expiresInDays: number | null;
}

export const EMPTY_FILE_REQUEST_DRAFT: FileRequestDraft = {
	title: '',
	instructions: '',
	maxFileMegabytes: null,
	maxFiles: null,
	maxTotalMegabytes: null,
	allowedTypes: '',
	requireSignIn: false,
	expiresInDays: null
};

export type FileRequestStatus = 'open' | 'closed' | 'expired';

export interface FileRequestManagerDeps {
	requests: FileRequestsApi;
	clipboard: Clipboard;
	origin: string;
	now?: () => number;
	timers?: Timers;
}

const MIB = 1024 * 1024;
const MIME_PATTERN = /^[a-z0-9][a-z0-9!#$&^_.+-]*\/(\*|[a-z0-9][a-z0-9!#$&^_.+-]*)$/i;

const positiveWhole = (value: number | null) => value === null || (Number.isInteger(value) && value > 0);
const positive = (value: number | null) => value === null || (Number.isFinite(value) && value > 0);

export function parseMimeTypes(text: string): string[] {
	return text.split(/[\s,]+/).filter((part) => part !== '');
}

/** Why the draft cannot be sent, or null. */
export function fileRequestDraftProblem(draft: FileRequestDraft): string | null {
	if (draft.title.trim() === '') return 'Give the request a title.';
	if (!positive(draft.maxFileMegabytes) || !positive(draft.maxTotalMegabytes)) return 'Size limits must be more than 0 MB.';
	if (!positiveWhole(draft.maxFiles)) return 'The file limit must be a whole number, 1 or more.';
	if (!positiveWhole(draft.expiresInDays)) return 'Expiry must be a whole number of days, 1 or more.';
	const invalid = parseMimeTypes(draft.allowedTypes).find((type) => !MIME_PATTERN.test(type));
	return invalid ? `"${invalid}" is not a file type such as application/pdf or image/*.` : null;
}

const bytes = (megabytes: number | null) => (megabytes === null ? null : Math.floor(megabytes * MIB));

/**
 * The file requests of one folder: list with upload counts, create, close, delete. A new
 * request's URL is shown once, like a share link's.
 */
export class FileRequestManagerVM {
	requests = $state<FileRequest[]>([]);
	nextPageToken = $state<string | undefined>(undefined);
	createdUrl = $state<string | null>(null);
	copied = $state(false);
	formError = $state<string | null>(null);
	readonly errors: ErrorPresenterVM;
	readonly #deps: FileRequestManagerDeps;
	#folderId: string | null = null;

	constructor(deps: FileRequestManagerDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	async open(folderId: string): Promise<void> {
		this.#folderId = folderId;
		await this.errors.run(async () => {
			const page = await this.#deps.requests.listFileRequests(folderId);
			this.requests = page.items;
			this.nextPageToken = page.nextPageToken;
		});
	}

	async loadMore(): Promise<void> {
		const folderId = this.#folderId;
		const pageToken = this.nextPageToken;
		if (!folderId || !pageToken) return;
		await this.errors.run(async () => {
			const page = await this.#deps.requests.listFileRequests(folderId, pageToken);
			this.requests = [...this.requests, ...page.items];
			this.nextPageToken = page.nextPageToken;
		});
	}

	status(request: FileRequest): FileRequestStatus {
		if (request.closedAt) return 'closed';
		if (request.expiresAt && Date.parse(request.expiresAt) <= this.#now()) return 'expired';
		return 'open';
	}

	async create(draft: FileRequestDraft): Promise<boolean> {
		const folderId = this.#folderId;
		this.formError = fileRequestDraftProblem(draft);
		if (!folderId || this.formError) return false;
		const body = this.#request(draft);
		const done = await this.errors.run(async () => {
			const created = await this.#deps.requests.createFileRequest(folderId, body);
			this.requests = [created.request, ...this.requests];
			this.createdUrl = absoluteUrl(created.url, this.#deps.origin);
			this.copied = false;
			return true;
		});
		return done === true;
	}

	async copy(): Promise<void> {
		const url = this.createdUrl;
		if (!url) return;
		await this.errors.run(async () => {
			await this.#deps.clipboard.writeText(url);
			this.copied = true;
		});
	}

	forgetCreated(): void {
		this.createdUrl = null;
		this.copied = false;
	}

	/** Its link then answers 410; uploaded files stay. */
	async close(request: FileRequest): Promise<void> {
		await this.errors.run(async () => {
			const updated = await this.#deps.requests.updateFileRequest(request.id, { closed: true });
			this.requests = this.requests.map((r) => (r.id === updated.id ? updated : r));
		});
	}

	async remove(request: FileRequest): Promise<void> {
		await this.errors.run(async () => {
			await this.#deps.requests.deleteFileRequest(request.id);
			this.requests = this.requests.filter((r) => r.id !== request.id);
		});
	}

	#now(): number {
		return (this.#deps.now ?? Date.now)();
	}

	#request(draft: FileRequestDraft): CreateFileRequest {
		const instructions = draft.instructions.trim();
		return {
			title: draft.title.trim(),
			instructions: instructions === '' ? null : instructions,
			maxFileBytes: bytes(draft.maxFileMegabytes),
			maxFiles: draft.maxFiles,
			maxTotalBytes: bytes(draft.maxTotalMegabytes),
			allowedMimeTypes: parseMimeTypes(draft.allowedTypes),
			requireSignIn: draft.requireSignIn,
			expiresAt: expiresAfterDays(this.#now(), draft.expiresInDays)
		};
	}
}
