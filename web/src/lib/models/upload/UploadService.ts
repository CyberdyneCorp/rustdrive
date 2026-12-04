/** Where an upload goes: a new file in this folder. */
export interface UploadTarget {
	parentId: string;
}

export interface UploadEvents {
	/** Bytes the server has been sent so far, of `total`. */
	onProgress(sent: number, total: number): void;
	/** The server committed the file. */
	onSuccess(): void;
	/** The upload stopped; `error` is an ApiError, a network TypeError or another Error. */
	onError(error: unknown): void;
}

/** Controls one running upload. */
export interface UploadHandle {
	/** Stops sending; the server keeps what it has. */
	pause(): Promise<void>;
	/** Continues from the server's offset. */
	resume(): void;
	/** Stops and deletes the upload on the server. */
	cancel(): Promise<void>;
}

/** An unfinished upload remembered by this tab, e.g. after a reload. Holds no token. */
export interface StoredUpload {
	key: string;
	name: string;
	parentId: string;
	size: number;
	url: string;
}

/** Resumable uploads (tus). */
export interface UploadService {
	/**
	 * Uploads `file` into the target folder. If this tab already started uploading the same file
	 * to the same folder (before a reload, say), it continues from the server's offset.
	 */
	start(file: File, target: UploadTarget, events: UploadEvents): UploadHandle;
	/** Unfinished uploads remembered by this tab. */
	stored(): Promise<StoredUpload[]>;
	/** Deletes a remembered upload on the server and forgets it. */
	discard(upload: StoredUpload): Promise<void>;
}
