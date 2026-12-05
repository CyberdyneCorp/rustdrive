import { ApiError } from '../problem';
import type { DriveApi } from './DriveApi';
import type { DriveFile } from './types';

/** More levels than the server's depth limit allows; stops a cyclic answer from looping forever. */
export const MAX_ANCESTORS = 256;

type FileReader = Pick<DriveApi, 'getFile'>;

/**
 * The folders from the drive root down to `folder`, both included. With `readableOnly`, the path
 * starts at the highest folder the caller can read instead, for a folder shared with them in a
 * drive they cannot read: the first ancestor the API answers 404 for ends it.
 */
export async function loadAncestors(api: FileReader, folder: DriveFile, readableOnly = false): Promise<DriveFile[]> {
	const path = [folder];
	let current: DriveFile | null = folder;
	while (current.parentId) {
		if (path.length >= MAX_ANCESTORS) throw new Error('folder path is deeper than any drive allows');
		current = await (readableOnly ? readable(api, current.parentId) : api.getFile(current.parentId));
		if (!current) break;
		path.unshift(current);
	}
	return path;
}

async function readable(api: FileReader, fileId: string): Promise<DriveFile | null> {
	try {
		return await api.getFile(fileId);
	} catch (error) {
		if (error instanceof ApiError && error.status === 404) return null;
		throw error;
	}
}
