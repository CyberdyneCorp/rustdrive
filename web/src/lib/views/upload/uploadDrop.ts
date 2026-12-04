import { looseFile, type PickedFile } from '$lib/models/upload/pickedFile';

/**
 * The files of a drop, including the files inside dropped folders (with their folder path).
 * Call it inside the drop handler: the browser empties `items` once the event returns, so the
 * entries are taken synchronously and only read afterwards.
 */
export function droppedFiles(data: DataTransfer | null): Promise<PickedFile[]> {
	if (!data) return Promise.resolve([]);
	const items = [...data.items].filter((item) => item.kind === 'file');
	if (items.length === 0) return Promise.resolve([...data.files].map(looseFile));
	const reads = items.map((item) => {
		const entry = item.webkitGetAsEntry?.();
		if (entry) return readEntry(entry, []);
		const file = item.getAsFile();
		return Promise.resolve(file ? [looseFile(file)] : []);
	});
	return Promise.all(reads).then((lists) => lists.flat());
}

async function readEntry(entry: FileSystemEntry, folders: string[]): Promise<PickedFile[]> {
	if (isDirectory(entry)) {
		const path = [...folders, entry.name];
		const children = await readAllEntries(entry.createReader());
		const lists = await Promise.all(children.map((child) => readEntry(child, path)));
		return lists.flat();
	}
	if (isFile(entry)) {
		const file = await new Promise<File>((resolve, reject) => entry.file(resolve, reject));
		return [{ file, folders }];
	}
	return [];
}

/** `readEntries` answers in batches; an empty batch means the folder is done. */
async function readAllEntries(reader: FileSystemDirectoryReader): Promise<FileSystemEntry[]> {
	const all: FileSystemEntry[] = [];
	for (;;) {
		const batch = await new Promise<FileSystemEntry[]>((resolve, reject) => reader.readEntries(resolve, reject));
		if (batch.length === 0) return all;
		all.push(...batch);
	}
}

function isDirectory(entry: FileSystemEntry): entry is FileSystemDirectoryEntry {
	return entry.isDirectory;
}

function isFile(entry: FileSystemEntry): entry is FileSystemFileEntry {
	return entry.isFile;
}
