import type { PreviousUpload, UrlStorage } from 'tus-js-client';

const PREFIX = 'rustdrive.upload::';

/**
 * tus URL storage on a Web Storage area (the app passes `sessionStorage`, so it lives as long as
 * the tab). An entry holds the upload URL, size, name and parent folder: never a token.
 */
export class UploadUrlStorage implements UrlStorage {
	readonly #storage: Storage;
	#next = 0;

	constructor(storage: Storage) {
		this.#storage = storage;
	}

	async findAllUploads(): Promise<PreviousUpload[]> {
		return this.#entries(PREFIX);
	}

	async findUploadsByFingerprint(fingerprint: string): Promise<PreviousUpload[]> {
		return this.#entries(`${PREFIX}${fingerprint}::`);
	}

	async removeUpload(urlStorageKey: string): Promise<void> {
		this.#storage.removeItem(urlStorageKey);
	}

	async addUpload(fingerprint: string, upload: PreviousUpload): Promise<string> {
		const key = `${PREFIX}${fingerprint}::${Date.now()}-${this.#next++}`;
		const { urlStorageKey: _key, ...entry } = upload;
		this.#storage.setItem(key, JSON.stringify(entry));
		return key;
	}

	#entries(prefix: string): PreviousUpload[] {
		const found: PreviousUpload[] = [];
		for (const key of this.#keys()) {
			if (!key.startsWith(prefix)) continue;
			const entry = parse(this.#storage.getItem(key));
			if (entry) found.push({ ...entry, urlStorageKey: key });
		}
		return found;
	}

	#keys(): string[] {
		const keys: string[] = [];
		for (let i = 0; i < this.#storage.length; i++) {
			const key = this.#storage.key(i);
			if (key !== null) keys.push(key);
		}
		return keys;
	}
}

/** A malformed entry is skipped rather than blocking every upload. */
function parse(value: string | null): PreviousUpload | null {
	if (value === null) return null;
	try {
		const entry: unknown = JSON.parse(value);
		return typeof entry === 'object' && entry !== null ? (entry as PreviousUpload) : null;
	} catch {
		return null;
	}
}
