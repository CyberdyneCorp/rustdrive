import * as tus from 'tus-js-client';
import type { TokenSource } from '../auth/AuthService';
import { apiUrl } from '../http/apiFetch';
import { apiErrorFromResponse } from '../problem';
import { hookRejectionReason } from './hookRejection';
import type { StoredUpload, UploadEvents, UploadHandle, UploadService, UploadTarget } from './UploadService';

/** The server takes chunks in multiples of 5 MiB, the S3 minimum part size, except the last (A7). */
export const CHUNK_MULTIPLE = 5 * 1024 * 1024;
export const DEFAULT_CHUNK_SIZE = 2 * CHUNK_MULTIPLE;
const DEFAULT_RETRY_DELAYS = [0, 1_000, 3_000, 5_000, 10_000];

export interface TusUploadServiceOptions {
	apiBaseUrl: string;
	tokens: TokenSource;
	/** Remembers unfinished uploads; the app passes UploadUrlStorage over sessionStorage. */
	urlStorage: tus.UrlStorage;
	/** A positive multiple of CHUNK_MULTIPLE. */
	chunkSize?: number;
	retryDelays?: number[];
	/** Tests replace the browser's XHR stack and Blob reader. */
	transport?: Pick<tus.UploadOptions, 'httpStack' | 'fileReader'>;
}

export function assertChunkSize(size: number): number {
	if (!Number.isInteger(size) || size <= 0 || size % CHUNK_MULTIPLE !== 0) {
		throw new Error(`upload chunk size must be a positive multiple of ${CHUNK_MULTIPLE} bytes: ${size}`);
	}
	return size;
}

/** 507 `quota_exceeded`: the storage is full, and sending again cannot help until usage changes. */
const INSUFFICIENT_STORAGE = 507;

/**
 * Retries what tus retries by default (network, 5xx, 409, 423) except a quota refusal (507),
 * plus one 401 after a token refresh.
 */
function retryable(status: number): boolean {
	if (status === INSUFFICIENT_STORAGE) return false;
	return status === 0 || status >= 500 || status === 409 || status === 423;
}

/** Turns a tus failure into what the rest of the app throws: ApiError or a network TypeError. */
export async function uploadError(error: Error): Promise<unknown> {
	const response = (error as Partial<tus.DetailedError>).originalResponse;
	const status = response?.getStatus() ?? 0;
	if (!response || status < 200 || status > 599) {
		return (error as Partial<tus.DetailedError>).originalRequest ? new TypeError('upload request failed') : error;
	}
	const body = new Response(response.getBody() || null, {
		status,
		headers: { 'content-type': response.getHeader('Content-Type') ?? '' }
	});
	return apiErrorFromResponse(body);
}

/** UploadService on tus-js-client against `/v1/uploads`. */
export class TusUploadService implements UploadService {
	readonly #endpoint: URL;
	readonly #tokens: TokenSource;
	readonly #urlStorage: tus.UrlStorage;
	readonly #chunkSize: number;
	readonly #retryDelays: number[];
	readonly #transport: TusUploadServiceOptions['transport'];

	constructor(options: TusUploadServiceOptions) {
		this.#endpoint = apiUrl(options.apiBaseUrl, '/v1/uploads');
		this.#tokens = options.tokens;
		this.#urlStorage = options.urlStorage;
		this.#chunkSize = assertChunkSize(options.chunkSize ?? DEFAULT_CHUNK_SIZE);
		this.#retryDelays = options.retryDelays ?? DEFAULT_RETRY_DELAYS;
		this.#transport = options.transport;
	}

	start(file: File, target: UploadTarget, events: UploadEvents): UploadHandle {
		const upload = new tus.Upload(file, {
			...this.#requestOptions(),
			endpoint: this.#endpoint.href,
			chunkSize: this.#chunkSize,
			retryDelays: this.#retryDelays,
			metadata: { name: file.name, parentId: target.parentId },
			fingerprint: async (f) => fingerprint(f, target),
			urlStorage: this.#urlStorage,
			storeFingerprintForResuming: true,
			removeFingerprintOnSuccess: true,
			onProgress: (sent, total) => events.onProgress(sent, total),
			onSuccess: () => events.onSuccess(),
			onError: (error) => void this.#failed(error, upload, fingerprint(file, target)).then((e) => events.onError(e))
		});
		return new TusHandle(upload, events);
	}

	async stored(): Promise<StoredUpload[]> {
		const uploads = await this.#urlStorage.findAllUploads();
		return uploads.flatMap((upload) => {
			const stored = toStored(upload);
			return stored ? [stored] : [];
		});
	}

	async discard(upload: StoredUpload): Promise<void> {
		try {
			await tus.Upload.terminate(upload.url, { ...this.#requestOptions(), retryDelays: [] });
		} catch (error) {
			// Already gone on the server (expired or finished): forgetting it is all that is left.
			const status = (error as Partial<tus.DetailedError>).originalResponse?.getStatus();
			if (status !== 404 && status !== 410) throw await uploadError(error as Error);
		}
		await this.#urlStorage.removeUpload(upload.key);
	}

	/**
	 * The error to report. A hook rejection aborted the upload on the server, so this tab forgets
	 * it rather than offering to resume it after a reload.
	 */
	async #failed(error: Error, upload: tus.Upload, key: string): Promise<unknown> {
		const reported = await uploadError(error);
		if (hookRejectionReason(reported) !== null) await this.#forget(key, upload.url).catch(() => undefined);
		return reported;
	}

	/** Forgets the stored entry of the upload at `url`; other uploads of the same file stay. */
	async #forget(fingerprint: string, url: string | null): Promise<void> {
		for (const stored of await this.#urlStorage.findUploadsByFingerprint(fingerprint)) {
			if (stored.uploadUrl === url) await this.#urlStorage.removeUpload(stored.urlStorageKey);
		}
	}

	/** Sends the bearer token, only to the API origin, and renews it once after a 401. */
	#requestOptions(): tus.UploadOptions {
		let forceRefresh = false;
		const origin = this.#endpoint.origin;
		return {
			...this.#transport,
			onBeforeRequest: async (req) => {
				if (new URL(req.getURL()).origin !== origin) {
					throw new Error(`refusing to send the upload to another origin: ${req.getURL()}`);
				}
				const token = await this.#tokens.accessToken(forceRefresh ? { forceRefresh } : undefined);
				forceRefresh = false;
				req.setHeader('Authorization', `Bearer ${token}`);
			},
			onShouldRetry: (error, attempt) => {
				const status = error.originalResponse?.getStatus() ?? 0;
				if (status === 401 && attempt === 0) {
					forceRefresh = true;
					return true;
				}
				return retryable(status);
			}
		};
	}
}

/** Same file into the same folder: resumes. Holds no secret, since storage keys contain it. */
function fingerprint(file: File, target: UploadTarget): string {
	return ['rustdrive', target.parentId, file.size, file.lastModified, file.type, file.name].join('/');
}

function toStored(upload: tus.PreviousUpload): StoredUpload | null {
	const { name, parentId } = upload.metadata ?? {};
	if (!upload.uploadUrl || !name || !parentId) return null;
	return { key: upload.urlStorageKey, name, parentId, size: upload.size ?? 0, url: upload.uploadUrl };
}

/**
 * Starts after looking for an earlier upload of the same file to resume. When that lookup fails
 * the upload reports the error, and the next `resume()` looks again.
 */
class TusHandle implements UploadHandle {
	readonly #upload: tus.Upload;
	readonly #events: UploadEvents;
	#ready: Promise<boolean>;
	#paused = false;

	constructor(upload: tus.Upload, events: UploadEvents) {
		this.#upload = upload;
		this.#events = events;
		this.#ready = this.#prepare();
		this.#startWhenReady();
	}

	async pause(): Promise<void> {
		this.#paused = true;
		await this.#ready;
		await this.#upload.abort(false);
	}

	resume(): void {
		this.#paused = false;
		const ready = this.#ready;
		void ready.then((ok) => {
			if (!ok && this.#ready === ready) this.#ready = this.#prepare();
			this.#startWhenReady();
		});
	}

	async cancel(): Promise<void> {
		this.#paused = true;
		await this.#ready;
		try {
			await this.#upload.abort(true);
		} catch (error) {
			throw await uploadError(error as Error);
		}
	}

	#prepare(): Promise<boolean> {
		return this.#resumePrevious().catch((error: unknown) => {
			this.#events.onError(error);
			return false;
		});
	}

	#startWhenReady(): void {
		void this.#ready.then((ok) => {
			if (ok && !this.#paused) this.#upload.start();
		});
	}

	async #resumePrevious(): Promise<boolean> {
		const previous = await this.#upload.findPreviousUploads();
		const latest = previous.sort((a, b) => b.creationTime.localeCompare(a.creationTime))[0];
		if (latest) this.#upload.resumeFromPreviousUpload(latest);
		return true;
	}
}
