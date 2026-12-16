import type { DriveFile, Page } from '../drive/types';
import { ApiError } from '../problem';
import type { Version, VersionPatch, VersionsApi } from './VersionsApi';

/**
 * In-memory versions of the files of a FakeDriveApi-like file map, with the server's rules:
 * restore adds a new current version, the current version cannot be deleted (409).
 */
export class FakeVersionsApi implements VersionsApi {
	readonly versions = new Map<string, Version[]>();
	/** Versions the organization's retention rules keep: deleting one is 409 `retained`. */
	readonly retained = new Set<string>();
	pageSize = 100;
	readonly #files: Map<string, DriveFile>;
	#next = 1;

	constructor(files: Map<string, DriveFile>) {
		this.#files = files;
	}

	/** Adds a new current version of `fileId`, with `size` bytes. */
	addVersion(fileId: string, size: number): Version {
		const list = this.versions.get(fileId) ?? [];
		const version: Version = {
			id: `v${this.#next++}`,
			fileId,
			number: list.length + 1,
			size,
			mimeType: 'application/octet-stream',
			keepForever: false,
			current: true,
			createdBy: 'ada',
			createdAt: `2026-12-0${Math.min(list.length + 1, 9)}T10:00:00Z`
		};
		const updated = [version, ...list.map((v) => ({ ...v, current: false }))];
		this.versions.set(fileId, updated);
		const file = this.#files.get(fileId);
		if (file) this.#files.set(fileId, { ...file, size, currentVersionId: version.id });
		return version;
	}

	async listVersions(fileId: string, pageToken?: string): Promise<Page<Version>> {
		const all = this.#list(fileId);
		const start = pageToken ? Number(pageToken) : 0;
		const end = start + this.pageSize;
		const items = all.slice(start, end);
		return end < all.length ? { items, nextPageToken: String(end) } : { items };
	}

	async updateVersion(fileId: string, versionId: string, patch: VersionPatch): Promise<Version> {
		const version = this.#get(fileId, versionId);
		const updated: Version = {
			...version,
			label: patch.label === undefined ? version.label : patch.label || null,
			keepForever: patch.keepForever ?? version.keepForever
		};
		this.versions.set(fileId, this.#list(fileId).map((v) => (v.id === versionId ? updated : v)));
		return updated;
	}

	async restoreVersion(fileId: string, versionId: string): Promise<Version> {
		return this.addVersion(fileId, this.#get(fileId, versionId).size);
	}

	async deleteVersion(fileId: string, versionId: string): Promise<void> {
		const version = this.#get(fileId, versionId);
		if (version.current) {
			throw new ApiError({ status: 409, code: 'precondition_failed', title: 'The current version cannot be deleted.' });
		}
		if (this.retained.has(versionId)) throw new ApiError({ status: 409, code: 'retained', title: 'Conflict' });
		this.versions.set(fileId, this.#list(fileId).filter((v) => v.id !== versionId));
	}

	#list(fileId: string): Version[] {
		const list = this.versions.get(fileId);
		if (!list) throw new ApiError({ status: 404, code: 'not_found', title: 'Not found.' });
		return list;
	}

	#get(fileId: string, versionId: string): Version {
		const version = this.#list(fileId).find((v) => v.id === versionId);
		if (!version) throw new ApiError({ status: 404, code: 'not_found', title: 'Not found.' });
		return version;
	}
}
