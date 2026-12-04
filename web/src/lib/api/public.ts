import { apiUrl } from '$lib/models/http/apiFetch';
import { ApiError, apiErrorFromResponse } from '$lib/models/problem';

/**
 * The public API behind share links (`/v1/s/{token}...`) and file requests (`/v1/r/{token}...`).
 *
 * The token in the path is the only credential. This client is built from the API base URL alone:
 * it has no access to the auth service, strips any `Authorization` header a caller passes, and
 * sends no cookies, so a visitor's session never reaches a public endpoint.
 */

/** `s`: a share link; `r`: a file request. */
export type PublicScope = 's' | 'r';

// Local stand-ins for the phase-2 public DTOs, which are not in `$lib/api/generated` yet. Wave 2
// replaces them with the generated `Schema<...>` types; they name only what the route shells read.

/** The role a share link grants on its node and the node's descendants. */
export type PublicLinkRole = 'view' | 'comment' | 'edit';

/** `GET /v1/s/{token}`. */
export interface PublicShareLink {
	role: PublicLinkRole;
}

/** `GET /v1/r/{token}`. */
export interface PublicFileRequest {
	title: string;
}

export interface PublicApiClient {
	/**
	 * Sends a request to `/v1/{scope}/{token}{subpath}` and resolves to a 2xx response. Rejects with
	 * an ApiError for any other status, and with the fetch TypeError on a network failure.
	 */
	request(scope: PublicScope, token: string, subpath?: string, init?: RequestInit): Promise<Response>;
	shareLink(token: string): Promise<PublicShareLink>;
	fileRequest(token: string): Promise<PublicFileRequest>;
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
 * is empty or starts with `/`. Throws a 404 ApiError for a token that cannot be a path segment.
 */
export function publicApiPath(scope: PublicScope, token: string, subpath = ''): string {
	if (token === '' || DOT_SEGMENT.test(token)) throw unknownToken();
	if (subpath !== '' && !subpath.startsWith('/')) {
		throw new Error(`public API subpath must be empty or start with "/": ${subpath}`);
	}
	return `/v1/${scope}/${encodeURIComponent(token)}${subpath}`;
}

const JSON_HEADERS = { Accept: 'application/json' };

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

	const getJson = async <T>(scope: PublicScope, token: string): Promise<T> => {
		const response = await request(scope, token, '', { headers: JSON_HEADERS });
		return (await response.json()) as T;
	};

	return {
		request,
		shareLink: (token) => getJson<PublicShareLink>('s', token),
		fileRequest: (token) => getJson<PublicFileRequest>('r', token)
	};
}
