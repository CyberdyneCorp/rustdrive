/**
 * The files of a drop, without dropped folders (browsers list a folder as an empty File).
 * Folder upload is not supported yet.
 */
export function droppedFiles(data: DataTransfer | null): File[] {
	if (!data) return [];
	const items = [...data.items].filter((item) => item.kind === 'file');
	if (items.length === 0) return [...data.files];
	return items.flatMap((item) => {
		if (item.webkitGetAsEntry?.()?.isDirectory) return [];
		const file = item.getAsFile();
		return file ? [file] : [];
	});
}
