import type { DriveFile } from '$lib/models/drive/types';
import type { IconName } from './icons';

/** The kinds the file list tells apart by icon and color (drive-browser spec, file list). */
export type FileType = 'folder' | 'shortcut' | 'document' | 'pdf' | 'image' | 'audio' | 'video' | 'archive' | 'code' | 'other';

const BY_MIME_PREFIX: Array<[string, FileType]> = [
	['image/', 'image'],
	['audio/', 'audio'],
	['video/', 'video'],
	['text/', 'document']
];

const BY_MIME: Record<string, FileType> = {
	'application/pdf': 'pdf',
	'application/zip': 'archive',
	'application/gzip': 'archive',
	'application/x-tar': 'archive',
	'application/x-7z-compressed': 'archive',
	'application/vnd.rar': 'archive',
	'application/json': 'code',
	'application/javascript': 'code',
	'application/xml': 'code',
	'application/msword': 'document',
	'application/rtf': 'document'
};

const EXTENSIONS: Record<Exclude<FileType, 'folder' | 'shortcut' | 'other'>, string[]> = {
	pdf: ['pdf'],
	image: ['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'heic', 'avif'],
	audio: ['mp3', 'wav', 'flac', 'ogg', 'm4a'],
	video: ['mp4', 'mov', 'webm', 'mkv', 'avi'],
	archive: ['zip', 'gz', 'tgz', 'tar', '7z', 'rar', 'xz'],
	document: ['txt', 'md', 'doc', 'docx', 'odt', 'rtf', 'csv', 'xls', 'xlsx', 'ods', 'ppt', 'pptx', 'odp'],
	code: ['rs', 'ts', 'js', 'py', 'go', 'json', 'yaml', 'yml', 'toml', 'html', 'css', 'sh', 'sql', 'tex', 'c', 'cpp', 'h', 'sol', 'sv']
};

const BY_EXTENSION = new Map<string, FileType>(
	Object.entries(EXTENSIONS).flatMap(([type, extensions]) => extensions.map((ext) => [ext, type as FileType] as const))
);

function byMime(mime: string): FileType | undefined {
	if (BY_MIME[mime]) return BY_MIME[mime];
	if (mime.includes('officedocument') || mime.includes('opendocument')) return 'document';
	return BY_MIME_PREFIX.find(([prefix]) => mime.startsWith(prefix))?.[1];
}

function byExtension(name: string): FileType | undefined {
	const dot = name.lastIndexOf('.');
	return dot > 0 ? BY_EXTENSION.get(name.slice(dot + 1).toLowerCase()) : undefined;
}

/** The type of an entry: folders and shortcuts by kind, files by extension, then by MIME type. */
export function fileType(file: Pick<DriveFile, 'kind' | 'name' | 'mimeType'>): FileType {
	if (file.kind === 'folder') return 'folder';
	if (file.kind !== 'file') return 'shortcut';
	return byExtension(file.name) ?? byMime((file.mimeType ?? '').toLowerCase()) ?? 'other';
}

const ICON_OF: Record<FileType, IconName> = {
	folder: 'folder',
	shortcut: 'shortcut',
	document: 'document',
	pdf: 'pdf',
	image: 'image',
	audio: 'audio',
	video: 'video',
	archive: 'archive',
	code: 'code',
	other: 'file'
};

export function fileIcon(type: FileType): IconName {
	return ICON_OF[type];
}
