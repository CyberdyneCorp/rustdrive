import type { DriveFile } from '../drive/types';

/** How a file is previewed. Everything else gets the details and a download action. */
export type PreviewKind = 'image' | 'pdf' | 'text' | 'markdown' | 'audio' | 'video';

/** What a file is previewed as: the kind, and the media type its content is labelled with. */
export interface PreviewType {
	kind: PreviewKind;
	mime: string;
}

const MiB = 1024 * 1024;

/**
 * The largest file each kind previews. The content is downloaded in full (the request needs the
 * bearer token, so the browser cannot stream it from a plain URL); larger files offer a download.
 */
export const PREVIEW_LIMITS: Record<PreviewKind, number> = {
	text: 2 * MiB,
	markdown: 2 * MiB,
	image: 25 * MiB,
	pdf: 100 * MiB,
	audio: 100 * MiB,
	video: 200 * MiB
};

/** The media types that are previewed. SVG is an image that can carry script, so it is not one. */
const KINDS: Record<string, PreviewKind> = {
	'image/png': 'image',
	'image/jpeg': 'image',
	'image/gif': 'image',
	'image/webp': 'image',
	'image/avif': 'image',
	'image/bmp': 'image',
	'application/pdf': 'pdf',
	'text/plain': 'text',
	'text/csv': 'text',
	'application/json': 'text',
	'text/markdown': 'markdown',
	'audio/mpeg': 'audio',
	'audio/ogg': 'audio',
	'audio/wav': 'audio',
	'audio/webm': 'audio',
	'audio/flac': 'audio',
	'audio/aac': 'audio',
	'video/mp4': 'video',
	'video/webm': 'video',
	'video/ogg': 'video'
};

/** Used when the stored media type is missing or generic. */
const BY_EXTENSION: Record<string, string> = {
	png: 'image/png',
	jpg: 'image/jpeg',
	jpeg: 'image/jpeg',
	gif: 'image/gif',
	webp: 'image/webp',
	avif: 'image/avif',
	bmp: 'image/bmp',
	pdf: 'application/pdf',
	txt: 'text/plain',
	log: 'text/plain',
	csv: 'text/csv',
	json: 'application/json',
	md: 'text/markdown',
	markdown: 'text/markdown',
	mp3: 'audio/mpeg',
	oga: 'audio/ogg',
	wav: 'audio/wav',
	flac: 'audio/flac',
	aac: 'audio/aac',
	mp4: 'video/mp4',
	m4v: 'video/mp4',
	webm: 'video/webm',
	ogv: 'video/ogg'
};

/**
 * Active content that would run script if a browser rendered it: never previewed, whatever the
 * other signal says (`report.html` stored as `text/plain`, or `image/svg+xml` named `logo.png`).
 */
const ACTIVE_TYPES = new Set(['text/html', 'application/xhtml+xml', 'image/svg+xml', 'text/xml', 'application/xml']);
const ACTIVE_EXTENSIONS = new Set(['html', 'htm', 'xhtml', 'shtml', 'mht', 'mhtml', 'svg', 'svgz', 'xml', 'xsl']);

function baseType(mime: string | null | undefined): string {
	return (mime ?? '').split(';')[0]!.trim().toLowerCase();
}

function extension(name: string): string {
	const dot = name.lastIndexOf('.');
	return dot < 0 ? '' : name.slice(dot + 1).toLowerCase();
}

/** How `file` is previewed, or null when it is not (folders, unknown and active content). */
export function previewType(file: Pick<DriveFile, 'kind' | 'name' | 'mimeType'>): PreviewType | null {
	if (file.kind !== 'file') return null;
	const declared = baseType(file.mimeType);
	const ext = extension(file.name);
	if (ACTIVE_TYPES.has(declared) || ACTIVE_EXTENSIONS.has(ext)) return null;
	const mime = own(KINDS, declared) ? declared : own(BY_EXTENSION, ext);
	return mime ? { kind: KINDS[mime]!, mime } : null;
}

/** A table lookup that never reaches Object.prototype (a file named `x.constructor`). */
function own<T>(table: Record<string, T>, key: string): T | undefined {
	return Object.hasOwn(table, key) ? table[key] : undefined;
}
