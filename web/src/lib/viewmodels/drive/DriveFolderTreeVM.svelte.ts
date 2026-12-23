import type { DriveApi } from '$lib/models/drive/DriveApi';
import { isFolder, type DriveFile } from '$lib/models/drive/types';
import type { ErrorPresenterVM } from '../ErrorPresenterVM.svelte';

/** One folder in the tree; its child folders load on first expand. */
export class FolderNode {
	/** Updated in place on reload, so a renamed folder keeps its expanded subtree. */
	folder = $state() as DriveFile;
	expanded = $state(false);
	/** Null until loaded. */
	children = $state<FolderNode[] | null>(null);

	constructor(folder: DriveFile) {
		this.folder = folder;
	}
}

/** The child folders of `parentId`. Folders are listed first, so paging stops at the first file. */
export async function loadChildFolders(api: Pick<DriveApi, 'listChildren'>, parentId: string): Promise<DriveFile[]> {
	const folders: DriveFile[] = [];
	let pageToken: string | undefined;
	do {
		const page = await api.listChildren(parentId, { orderBy: 'name', foldersFirst: true, pageToken, pageSize: 1000 });
		const found = page.items.filter(isFolder);
		folders.push(...found);
		if (found.length < page.items.length) break;
		pageToken = page.nextPageToken;
	} while (pageToken);
	return folders;
}

/** A drive's folder tree, used by the browser's side panel and the move/copy folder picker. */
export class DriveFolderTreeVM {
	root = $state<FolderNode | null>(null);
	/** The highlighted folder: the open one in the browser, the chosen one in a picker. */
	selectedId = $state<string | null>(null);

	readonly #api: Pick<DriveApi, 'listChildren'>;
	readonly #errors: ErrorPresenterVM;

	constructor(api: Pick<DriveApi, 'listChildren'>, errors: ErrorPresenterVM) {
		this.#api = api;
		this.#errors = errors;
	}

	/** Shows the tree of the drive whose root is `rootFolder`; keeps it when it already does. */
	setRoot(rootFolder: DriveFile): void {
		if (this.root?.folder.id === rootFolder.id) return;
		this.root = new FolderNode(rootFolder);
		this.selectedId = null;
	}

	/** The highlighted folder's node, once it is loaded. */
	get selected(): FolderNode | null {
		return this.selectedId === null ? null : this.#find(this.root, this.selectedId);
	}

	/** Whether the loaded part of the tree shows `folderId` somewhere below `ancestorId`. */
	isBelow(folderId: string, ancestorId: string): boolean {
		return folderId !== ancestorId && this.#find(this.#find(this.root, ancestorId), folderId) !== null;
	}

	select(node: FolderNode): void {
		this.selectedId = node.folder.id;
	}

	async toggle(node: FolderNode): Promise<void> {
		if (node.expanded) {
			node.expanded = false;
			return;
		}
		await this.expand(node);
	}

	async expand(node: FolderNode): Promise<void> {
		if (node.children === null) await this.#load(node);
		node.expanded = node.children !== null;
	}

	/** Expands the path from the root down to (not including) its last folder and selects that. */
	async reveal(path: readonly DriveFile[]): Promise<void> {
		const [first, ...rest] = path;
		if (!first) return;
		this.setRoot(first);
		let node = this.root;
		for (const folder of rest) {
			if (!node) break;
			await this.expand(node);
			node = node.children?.find((child) => child.folder.id === folder.id) ?? null;
		}
		this.selectedId = path.at(-1)?.id ?? null;
	}

	/** Reloads a folder's children if they were loaded, e.g. after a change in it. */
	async invalidate(folderId: string): Promise<void> {
		const node = this.#find(this.root, folderId);
		if (node?.children) await this.#load(node);
	}

	async #load(node: FolderNode): Promise<void> {
		const folders = await this.#errors.run(() => loadChildFolders(this.#api, node.folder.id));
		if (!folders) return;
		const previous = node.children ?? [];
		node.children = folders.map((folder) => reuse(previous.find((child) => child.folder.id === folder.id), folder));
	}

	#find(node: FolderNode | null, id: string): FolderNode | null {
		if (!node || node.folder.id === id) return node;
		for (const child of node.children ?? []) {
			const found = this.#find(child, id);
			if (found) return found;
		}
		return null;
	}
}

function reuse(existing: FolderNode | undefined, folder: DriveFile): FolderNode {
	if (!existing) return new FolderNode(folder);
	existing.folder = folder;
	return existing;
}
