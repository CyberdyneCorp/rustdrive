/** A file chosen for upload, with the folders it sits in below the chosen or dropped item. */
export interface PickedFile {
	file: File;
	/** Folder names from the top of the chosen folder down; empty for a file chosen on its own. */
	folders: string[];
}

/** A file chosen on its own: it goes straight into the target folder. */
export function looseFile(file: File): PickedFile {
	return { file, folders: [] };
}

/**
 * Files from a file input. A folder picker (`webkitdirectory`) names each file's place as
 * `webkitRelativePath`, e.g. `photos/2024/a.jpg`; a plain picker leaves it empty.
 */
export function pickedFromInput(files: Iterable<File>): PickedFile[] {
	return [...files].map((file) => {
		const folders = (file.webkitRelativePath ?? '').split('/').filter((part) => part !== '');
		folders.pop();
		return { file, folders };
	});
}
