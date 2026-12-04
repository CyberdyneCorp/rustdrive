import { apiUrl } from '$lib/models/http/apiFetch';
import { ApiError, apiErrorFromResponse } from '$lib/models/problem';
import type { Schema } from './generated';

/**
 * The public API behind share links (`/v1/s/{token}...`) and file requests (`/v1/r/{token}...`).
 *
 * The token in the path is the only credential. This client is built from the API base URL alone:
 * it has no access to the auth service, strips any `Authorization` header a caller passes, and
 * sends no cookies, so a visitor's session never reaches a public endpoint.
 */

/** `s`: a share link; `r`: a file request. */
export type PublicScope = 's' | 'r';

/** The role a share link grants on its node and the node's descendants. */
export type PublicLinkRole = Schema<'LinkRole'>;

/** `GET /v1/s/{token}`: the requested node and, for a folder, one page of its children. */
export type PublicShare = Schema<'PublicShare'>;

/** `GET /v1/r/{token}`: what an uploader sees before uploading. */
export type PublicFileRequest = Schema<'PublicFileRequest'>;

/** `POST /v1/r/{token}/uploads`: all an uploader learns about an accepted upload. */
export type UploadReceipt = Schema<'UploadReceipt'>;

/** Which node of a share link to open, and the link's password if it has one. */
export interface ShareLinkOptions {
	/** A node inside the linked subtree; the linked node when absent. */
	nodeId?: string;
	pageSize?: number;
	pageToken?: string;
	password?: string;
}

/** The uploaded file's name and, for an anonymous uploader, the name they give. */
export interface FileRequestUpload {
	name: string;
	uploaderName?: string;
}

/** Sent with every share-link request of a password-protected link. */
export const LINK_PASSWORD_HEADER = 'Rustdrive-Link-Password';

export interface PublicApiClient {
	/**
	 * Sends a request to `/v1/{scope}/{token}{subpath}` (`subpath` as in `publicApiPath`) and resolves to a 2xx response. Rejects with
	 * an ApiError for any other status, and with the fetch TypeError on a network failure.
	 */
	request(scope: PublicScope, token: string, subpath?: string, init?: RequestInit): Promise<Response>;
	shareLink(token: string, options?: ShareLinkOptions): Promise<PublicShare>;
	fileRequest(token: string): Promise<PublicFileRequest>;
	/** Uploads one file's bytes in one request (no resumable session), anonymously. */
	uploadToFileRequest(token: string, upload: FileRequestUpload, body: Blob): Promise<UploadReceipt>;
}

export interface PublicApiClientOptions {
	baseUrl: string;
	fetch?: typeof fetch;
	now?: () => number;
}

/**
 * `.` and `..` would be resolved as dot segments by URL parsing, so they are never tokens.
 * encodeURIComponent leaves `.` as it is but encodes `%`, so `%2e` cannot become one.
 */
const DOT_SEGMENT = /^\.{1,2}$/;

function unknownToken(): ApiError {
	return new ApiError({ title: 'Not found.', status: 404, code: 'not_found' });
}

/**
 * The API path for a public token, with the token percent-encoded as one path segment. `subpath`
 * is empty, a path that starts with `/`, or a query that starts with `?`. Throws a 404 ApiError for a
 * token that cannot be a path segment.
 */
export function publicApiPath(scope: PublicScope, token: string, subpath = ''): string {
	if (token === '' || DOT_SEGMENT.test(token)) throw unknownToken();
	if (subpath !== '' && !subpath.startsWith('/') && !subpath.startsWith('?')) {
		throw new Error(`public API subpath must be empty or start with "/" or "?": ${subpath}`);
	}
	return `/v1/${scope}/${encodeURIComponent(token)}${subpath}`;
}

const JSON_HEADERS = { Accept: 'application/json' };

/** `?key=value` for the options that are set, or an empty string. */
function queryString(params: Record<string, string | number | undefined>): string {
	const query = new URLSearchParams();
	for (const [key, value] of Object.entries(params)) {
		if (value !== undefined) query.set(key, String(value));
	}
	const text = query.toString();
	return text === '' ? '' : `?${text}`;
}

function passwordHeaders(password: string | undefined): Record<string, string> {
	return password === undefined ? JSON_HEADERS : { ...JSON_HEADERS, [LINK_PASSWORD_HEADER]: password };
}

export function createPublicApiClient(options: PublicApiClientOptions): PublicApiClient {
	const fetchFn = options.fetch ?? globalThis.fetch.bind(globalThis);
	const now = options.now ?? Date.now;

	const request: PublicApiClient['request'] = async (scope, token, subpath = '', init) => {
		const url = apiUrl(options.baseUrl, publicApiPath(scope, token, subpath));
		const headers = new Headers(init?.headers);
		headers.delete('Authorization');
		const response = await fetchFn(url, { ...init, headers, credentials: 'omit' });
		if (!response.ok) throw await apiErrorFromResponse(response, now());
		return response;
	};

	const getJson = async <T>(scope: PublicScope, token: string, subpath = '', init?: RequestInit): Promise<T> => {
		const response = await request(scope, token, subpath, { headers: JSON_HEADERS, ...init });
		return (await response.json()) as T;
	};

	return {
		request,
		// Queries name their keys: extra properties on an options object must not become parameters.
		shareLink: (token, options = {}) => {
			const { nodeId, pageSize, pageToken, password } = options;
			const query = queryString({ nodeId, pageSize, pageToken });
			return getJson<PublicShare>('s', token, query, { headers: passwordHeaders(password) });
		},
		fileRequest: (token) => getJson<PublicFileRequest>('r', token),
		uploadToFileRequest: (token, upload, body) =>
			getJson<UploadReceipt>('r', token, `/uploads${queryString({ name: upload.name, uploaderName: upload.uploaderName })}`, {
				method: 'POST',
				headers: { ...JSON_HEADERS, 'Content-Type': 'application/octet-stream' },
				body
			})
	};
}
