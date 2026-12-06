import type { PickerDriveApi } from '../accessKeys/RootFolderPickerVM.svelte';

/**
 * Looks up the names of the folders in `ids` that `known` does not name yet. A folder that cannot
 * be opened any more maps to null. Shared by the webhook and hook-binding filters.
 */
export async function lookUpFolderNames(
	files: Pick<PickerDriveApi, 'getFile'>,
	ids: readonly (string | null | undefined)[],
	known: Readonly<Record<string, string | null>>
): Promise<Record<string, string | null>> {
	const unknown = [...new Set(ids)].filter((id): id is string => !!id && !(id in known));
	const names = await Promise.all(
		unknown.map((id) =>
			files.getFile(id).then(
				(file) => file.name,
				() => null
			)
		)
	);
	return Object.fromEntries(unknown.map((id, i) => [id, names[i]!]));
}
