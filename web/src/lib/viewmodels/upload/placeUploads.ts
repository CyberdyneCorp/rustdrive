import type { DriveApi } from '$lib/models/drive/DriveApi';
import { ApiError } from '$lib/models/problem';
import type { PickedFile } from '$lib/models/upload/pickedFile';

export type FolderApi = Pick<DriveApi, 'createFolder' | 'listChildren'>;

/** Where picked files go: target folder ID to its files, and how many folders were created. */
export interface Placement {
	files: Map<string, File[]>;
	createdFolders: number;
}

/**
 * Recreates the folders of a folder upload under `parentId` and says which folder each file
 * goes to. A folder that already exists there is reused, so uploading the same folder twice
 * adds to it instead of failing. Rejects with the first error that is not a name conflict.
 */
export async function placeUploads(api: FolderApi, parentId: string, picked: readonly PickedFile[]): Promise<Placement> {
	const folders = new FolderPaths(api, parentId);
	const files = new Map<string, File[]>();
	for (const { file, folders: path } of picked) {
		const target = await folders.resolve(path);
		files.set(target, [...(files.get(target) ?? []), file]);
	}
	return { files, createdFolders: folders.created };
}

/** Folder IDs by path below one folder, creating each missing folder once. */
class FolderPaths {
	created = 0;
	readonly #api: FolderApi;
	readonly #root: string;
	readonly #ids = new Map<string, Promise<string>>();

	constructor(api: FolderApi, root: string) {
		this.#api = api;
		this.#root = root;
	}

	resolve(path: readonly string[]): Promise<string> {
		if (path.length === 0) return Promise.resolve(this.#root);
		const key = path.join('/');
		let id = this.#ids.get(key);
		if (!id) {
			const name = path[path.length - 1]!;
			id = this.resolve(path.slice(0, -1)).then((parent) => this.#ensure(parent, name));
			this.#ids.set(key, id);
		}
		return id;
	}

	async #ensure(parentId: string, name: string): Promise<string> {
		try {
			const folder = await this.#api.createFolder(parentId, name);
			this.created += 1;
			return folder.id;
		} catch (error) {
			const existing = isConflict(error) ? await this.#findFolder(parentId, name) : undefined;
			if (existing === undefined) throw error;
			return existing;
		}
	}

	async #findFolder(parentId: string, name: string): Promise<string | undefined> {
		let pageToken: string | undefined;
		do {
			const page = await this.#api.listChildren(parentId, { pageToken });
			const match = page.items.find((item) => item.name === name && item.kind === 'folder');
			if (match) return match.id;
			pageToken = page.nextPageToken;
		} while (pageToken);
		return undefined;
	}
}

function isConflict(error: unknown): boolean {
	return error instanceof ApiError && error.status === 409;
}
