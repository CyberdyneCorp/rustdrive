import type { Schema } from '$lib/api/generated';

export type Drive = Schema<'Drive'>;
export type DriveFile = Schema<'File'>;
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
}

export function isFolder(file: DriveFile): boolean {
	return file.kind === 'folder';
}

/** Turns the API's `null` "no next page" into `undefined`. */
export function pageOf<T>(items: T[], nextPageToken: string | null | undefined): Page<T> {
	return nextPageToken ? { items, nextPageToken } : { items };
}
