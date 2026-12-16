import type { DriveApi } from '$lib/models/drive/DriveApi';

export type ScopeDriveApi = Pick<DriveApi, 'getFile' | 'getDrive'>;

/** A folder's name; a drive's root folder is named after the drive. */
async function scopeName(files: ScopeDriveApi, folderId: string): Promise<string> {
	const folder = await files.getFile(folderId);
	if (folder.parentId) return folder.name;
	return files.getDrive(folder.driveId).then(
		(drive) => drive.name,
		() => folder.name
	);
}

/** The names of the folders in `ids`; null for one the caller cannot open. */
export async function lookUpScopeNames(
	files: ScopeDriveApi,
	ids: readonly string[]
): Promise<Record<string, string | null>> {
	const names = await Promise.all(
		[...new Set(ids)].map(async (id) => [id, await scopeName(files, id).catch(() => null)] as const)
	);
	return Object.fromEntries(names);
}
