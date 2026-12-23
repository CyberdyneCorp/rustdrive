import type { Schema } from '$lib/api/generated';

export type Drive = Schema<'Drive'>;
export type DriveFile = Schema<'File'>;
/** What emptying a trash did: items deleted for good, and items the retention rules kept. */
export type EmptiedTrash = Schema<'EmptiedTrash'>;
/** A folder something goes into, with the name people see (a drive's root shows the drive's name). */
export type FolderTarget = Pick<DriveFile, 'id' | 'name'>;
export type OrderBy = Schema<'OrderBy'>;
export type FilePatch = Schema<'UpdateFileRequest'>;
export type CopyTarget = Schema<'CopyFileRequest'>;

/** One page of a paged list; `nextPageToken` is absent on the last page. */
export interface Page<T> {
	items: T[];
	nextPageToken?: string;
}

export interface SortOrder {
	orderBy: OrderBy;
	descending: boolean;
}

export interface ListOptions extends Partial<SortOrder> {
	/** List folders before files (the API default). */
	foldersFirst?: boolean;
	pageToken?: string;
	pageSize?: number;
	/** Return each item's labels too (the `labels` expansion). */
	withLabels?: boolean;
}

/** Every property of a File except the expansions, which are returned only when named. */
export const FILE_PROPERTIES = [
	'id',
	'name',
	'kind',
	'driveId',
	'parentId',
	'size',
	'mimeType',
	'etag',
	'starred',
	'trashed',
	'trashedAt',
	'confidential',
	'description',
	'currentVersionId',
	'shortcutTargetId',
	'createdBy',
	'createdAt',
	'modifiedAt',
	'hasThumbnail',
	'canDescribe'
] as const;

/**
 * The `fields` value that asks for whole files plus their labels: `fields` selects properties,
 * and `labels` is an expansion returned only when named (D-3.7 C10).
 */
export const FIELDS_WITH_LABELS = [...FILE_PROPERTIES, 'labels'].join(',');

/** The `fields` query parameter for `withLabels`, or undefined for whole files. */
export function labelsField(withLabels: boolean | undefined): string | undefined {
	return withLabels ? FIELDS_WITH_LABELS : undefined;
}

export function isFolder(file: DriveFile): boolean {
	return file.kind === 'folder';
}

/** Turns the API's `null` "no next page" into `undefined`. */
export function pageOf<T>(items: T[], nextPageToken: string | null | undefined): Page<T> {
	return nextPageToken ? { items, nextPageToken } : { items };
}
