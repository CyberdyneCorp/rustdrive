import type { TokenSource } from '../auth/AuthService';
import { apiErrorFromResponse } from '../problem';

export type ApiFetch = (path: string, init?: RequestInit) => Promise<Response>;

export interface ApiFetchOptions {
	baseUrl: string;
	tokens: TokenSource;
	fetch?: typeof fetch;
	now?: () => number;
}

/**
 * Resolves `path` against the API base URL. Only paths starting with a single `/` that stay on the
 * API origin are accepted, so the bearer token is never sent to another origin.
 */
export function apiUrl(baseUrl: string, path: string): URL {
	const base = new URL(baseUrl);
	const url = new URL(path, base);
	if (!path.startsWith('/') || path.startsWith('//') || url.origin !== base.origin) {
		throw new Error(`API path must be a same-origin path starting with a single "/": ${path}`);
	}
	return url;
}

/** A stream body is consumed by the first send, so such a request cannot be replayed. */
function isReplayable(init: RequestInit | undefined): boolean {
	return !(init?.body instanceof ReadableStream);
}

/**
 * Fetch for the Rustdrive API: sends the in-memory access token as a bearer token, renews it once
 * on 401, and turns any non-2xx response into an ApiError. Network failures reject with the
 * underlying TypeError; an unrenewable session rejects with SessionExpiredError.
 *
 * The 401 retry re-sends `init`. A ReadableStream body cannot be re-sent, so such a request is not
 * retried and its 401 surfaces as an ApiError; pass a Blob, ArrayBuffer or string to get the retry.
 */
export function createApiFetch(options: ApiFetchOptions): ApiFetch {
	const fetchFn = options.fetch ?? globalThis.fetch.bind(globalThis);
	const now = options.now ?? Date.now;

	const send = (url: URL, init: RequestInit | undefined, token: string) => {
		const headers = new Headers(init?.headers);
		headers.set('Authorization', `Bearer ${token}`);
		return fetchFn(url, { ...init, headers });
	};

	return async (path, init) => {
		const url = apiUrl(options.baseUrl, path);
		let response = await send(url, init, await options.tokens.accessToken());
		if (response.status === 401 && isReplayable(init)) {
			response = await send(url, init, await options.tokens.accessToken({ forceRefresh: true }));
		}
		if (!response.ok) throw await apiErrorFromResponse(response, now());
		return response;
	};
}
