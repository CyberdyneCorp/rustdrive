import { ApiError } from './problem';

/** Shared by the in-memory fakes of the API: the failures they throw and the access levels they check. */

export function fail(status: number, code: string, title: string): never {
	throw new ApiError({ status, code, title });
}

export const invalid = (title: string) => fail(400, 'invalid_request', title);
export const forbidden = () => fail(403, 'forbidden', 'You do not have permission to do that.');
export const notFound = () => fail(404, 'not_found', 'Not found.');

/** What the caller holds on a file, weakest first; each level includes the ones before it. */
export type FileAccess = 'read' | 'comment' | 'write' | 'manage';
const LEVELS: FileAccess[] = ['read', 'comment', 'write', 'manage'];

/** Whether `held` includes `needed`. */
export function allows(held: FileAccess, needed: FileAccess): boolean {
	return LEVELS.indexOf(held) >= LEVELS.indexOf(needed);
}

/** Pages `items` with a numeric offset token, as the fakes' list methods do. */
export function pageOfItems<T>(items: T[], pageSize: number, pageToken?: string): { items: T[]; nextPageToken?: string } {
	const start = pageToken ? Number(pageToken) : 0;
	const end = start + pageSize;
	const page = items.slice(start, end);
	return end < items.length ? { items: page, nextPageToken: String(end) } : { items: page };
}
