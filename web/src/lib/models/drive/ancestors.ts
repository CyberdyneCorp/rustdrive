import type { DriveApi } from './DriveApi';
import type { DriveFile } from './types';

/** More levels than the server's depth limit allows; stops a cyclic answer from looping forever. */
export const MAX_ANCESTORS = 256;

/** The folders from the drive root down to `folder`, both included. */
export async function loadAncestors(api: Pick<DriveApi, 'getFile'>, folder: DriveFile): Promise<DriveFile[]> {
	const path = [folder];
	let current = folder;
	while (current.parentId) {
		if (path.length >= MAX_ANCESTORS) throw new Error('folder path is deeper than any drive allows');
		current = await api.getFile(current.parentId);
		path.unshift(current);
	}
	return path;
}
