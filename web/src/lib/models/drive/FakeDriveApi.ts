import { ApiError } from '../problem';
import type { DriveApi } from './DriveApi';
import type { CopyTarget, Drive, DriveFile, EmptiedTrash, FilePatch, ListOptions, Page } from './types';

const AT = '2026-12-01T10:00:00Z';

function problem(status: number, code: string, title: string): ApiError {
	return new ApiError({ status, code, title });
}

const notFound = () => problem(404, 'not_found', 'Not found.');

/**
 * An in-memory DriveApi for view-model tests: one tree per drive, with the server's name
 * conflict (409), not-found (404) and manage-only permanent delete (403) rules.
 */
export class FakeDriveApi implements DriveApi {
	readonly drives = new Map<string, Drive>();
	readonly files = new Map<string, DriveFile>();
	/** Every call, as `method:arg`, for asserting what the view model asked for. */
	readonly calls: string[] = [];
	/** Files the organization's retention rules keep: a permanent delete of one is 409 `retained`. */
	readonly retained = new Set<string>();
	pageSize = 100;
	/** Makes the next call to `method` fail with `error`. */
	readonly failNext = new Map<string, unknown>();
	#next = 1;

	addDrive(name: string, access: Drive['access'] = 'manage', kind: Drive['kind'] = 'personal'): Drive {
		const id = `drive-${this.#next++}`;
		const root = this.#put({ id: `root-of-${id}`, name, kind: 'folder', driveId: id });
		const drive: Drive = { id, name, kind, rootId: root.id, access, createdAt: AT };
		this.drives.set(id, drive);
		return drive;
	}

	addFolder(parentId: string, name: string): DriveFile {
		return this.#child(parentId, name, 'folder');
	}

	addFile(parentId: string, name: string, size = 10): DriveFile {
		return this.#put({ ...this.#child(parentId, name, 'file'), size });
	}

	children(parentId: string, trashed = false): DriveFile[] {
		return [...this.files.values()].filter((f) => f.parentId === parentId && f.trashed === trashed);
	}

	async listDrives(pageToken?: string): Promise<Page<Drive>> {
		this.#record('listDrives', pageToken);
		return this.#page([...this.drives.values()], pageToken);
	}

	async getDrive(driveId: string): Promise<Drive> {
		this.#record('getDrive', driveId);
		const drive = this.drives.get(driveId);
		if (!drive) throw notFound();
		return drive;
	}

	async getFile(fileId: string): Promise<DriveFile> {
		this.#record('getFile', fileId);
		return this.#get(fileId);
	}

	async listChildren(parentId: string, options: ListOptions = {}): Promise<Page<DriveFile>> {
		this.#record('listChildren', `${parentId}:${options.orderBy ?? 'name'}:${options.descending ?? false}`);
		this.#get(parentId);
		const sorted = this.children(parentId).sort(compare(options));
		return this.#page(sorted, options.pageToken);
	}

	async listTrash(driveId: string, pageToken?: string): Promise<Page<DriveFile>> {
		this.#record('listTrash', driveId);
		await this.getDrive(driveId);
		const trashed = [...this.files.values()].filter((f) => f.driveId === driveId && f.trashed);
		return this.#page(trashed, pageToken);
	}

	async createFolder(parentId: string, name: string): Promise<DriveFile> {
		this.#record('createFolder', name);
		return this.#child(parentId, name, 'folder');
	}

	async updateFile(fileId: string, patch: FilePatch): Promise<DriveFile> {
		this.#record('updateFile', fileId);
		const file = this.#get(fileId);
		const parentId = patch.parentId ?? file.parentId ?? null;
		const name = patch.name ?? file.name;
		if (parentId) this.#assertFree(parentId, name, fileId);
		return this.#put({ ...file, name, parentId, starred: patch.starred ?? file.starred, etag: `e${this.#next++}` });
	}

	async copyFile(fileId: string, target: CopyTarget): Promise<DriveFile> {
		this.#record('copyFile', fileId);
		const file = this.#get(fileId);
		const copy = this.#child(target.parentId ?? file.parentId ?? '', target.name ?? file.name, file.kind);
		return this.#put({ ...copy, size: file.size });
	}

	async trashFile(fileId: string): Promise<DriveFile> {
		this.#record('trashFile', fileId);
		return this.#put({ ...this.#get(fileId), trashed: true, trashedAt: AT });
	}

	async restoreFile(fileId: string): Promise<DriveFile> {
		this.#record('restoreFile', fileId);
		const file = this.#get(fileId);
		if (file.parentId) this.#assertFree(file.parentId, file.name, fileId);
		return this.#put({ ...file, trashed: false, trashedAt: null });
	}

	async deleteFile(fileId: string): Promise<void> {
		this.#record('deleteFile', fileId);
		const file = this.#get(fileId);
		this.#assertManager(file.driveId);
		if (this.retained.has(fileId)) throw problem(409, 'retained', 'Conflict');
		this.files.delete(fileId);
	}

	async emptyTrash(driveId: string): Promise<EmptiedTrash> {
		this.#record('emptyTrash', driveId);
		this.#assertManager(driveId);
		const trashed = [...this.files.values()].filter((file) => file.driveId === driveId && file.trashed);
		const deleted = trashed.filter((file) => !this.retained.has(file.id));
		for (const file of deleted) this.files.delete(file.id);
		return { deleted: deleted.length, kept: trashed.length - deleted.length };
	}

	#record(method: string, arg = ''): void {
		this.calls.push(`${method}:${arg}`);
		const failure = this.failNext.get(method);
		if (failure === undefined) return;
		this.failNext.delete(method);
		throw failure;
	}

	#get(fileId: string): DriveFile {
		const file = this.files.get(fileId);
		if (!file) throw notFound();
		return file;
	}

	#child(parentId: string, name: string, kind: DriveFile['kind']): DriveFile {
		const parent = this.#get(parentId);
		this.#assertFree(parentId, name);
		return this.#put({ id: `file-${this.#next++}`, name, kind, driveId: parent.driveId, parentId });
	}

	#assertFree(parentId: string, name: string, except?: string): void {
		const taken = this.children(parentId).some((f) => f.name === name && f.id !== except);
		if (taken) throw problem(409, 'name_conflict', 'An item with this name already exists.');
	}

	#assertManager(driveId: string): void {
		if (this.drives.get(driveId)?.access !== 'manage') {
			throw problem(403, 'forbidden', 'You do not have permission to do that.');
		}
	}

	#put(fields: Partial<DriveFile> & Pick<DriveFile, 'id' | 'name' | 'kind' | 'driveId'>): DriveFile {
		const file: DriveFile = {
			size: 0,
			etag: 'e0',
			starred: false,
			trashed: false,
			confidential: false,
			createdBy: 'ada',
			createdAt: AT,
			modifiedAt: AT,
			...fields
		};
		this.files.set(file.id, file);
		return file;
	}

	#page<T>(items: T[], pageToken?: string): Page<T> {
		const start = pageToken ? Number(pageToken) : 0;
		const end = start + this.pageSize;
		const page = items.slice(start, end);
		return end < items.length ? { items: page, nextPageToken: String(end) } : { items: page };
	}
}

function compare(options: ListOptions): (a: DriveFile, b: DriveFile) => number {
	const sign = options.descending ? -1 : 1;
	const key = (f: DriveFile) => (options.orderBy === 'size' ? f.size : f.name);
	return (a, b) => {
		const folders = Number(b.kind === 'folder') - Number(a.kind === 'folder');
		if (folders !== 0) return folders;
		const ka = key(a);
		const kb = key(b);
		return ka < kb ? -sign : ka > kb ? sign : 0;
	};
}
