import type { AccessKey, AccessKeyKind } from '$lib/models/accessKeys/types';
import { formatDate } from '../drive/driveFormat';

export const KIND_LABELS: Record<AccessKeyKind, string> = {
	s3: 'S3 access key',
	webdav: 'WebDAV app password'
};

/** What the credential reaches: read-only or read-write, everywhere or one folder's subtree. */
export function scopeText(key: AccessKey, rootNames: Readonly<Record<string, string | null>>): string {
	const access = key.readOnly ? 'Read-only' : 'Read and write';
	if (!key.rootId) return `${access}, all drives`;
	const name = rootNames[key.rootId];
	if (name === undefined) return `${access}, one folder`;
	return name === null ? `${access}, a folder you can no longer open` : `${access}, ${name}`;
}

export function expiryText(key: AccessKey): string {
	return key.expiresAt ? formatDate(key.expiresAt) : 'Never';
}

export function lastUsedText(key: AccessKey): string {
	return key.lastUsedAt ? formatDate(key.lastUsedAt) : 'Never used';
}
