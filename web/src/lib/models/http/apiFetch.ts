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
 * Fetch for the Rustdrive API: sends the in-memory access token as a bearer token, renews it once
 * on 401, and turns any non-2xx response into an ApiError. Network failures reject with the
 * underlying TypeError; an unrenewable session rejects with SessionExpiredError.
 */
export function createApiFetch(options: ApiFetchOptions): ApiFetch {
	const fetchFn = options.fetch ?? globalThis.fetch.bind(globalThis);
	const now = options.now ?? Date.now;

	const send = (path: string, init: RequestInit | undefined, token: string) => {
		const headers = new Headers(init?.headers);
		headers.set('Authorization', `Bearer ${token}`);
		return fetchFn(new URL(path, options.baseUrl), { ...init, headers });
	};

	return async (path, init) => {
		let response = await send(path, init, await options.tokens.accessToken());
		if (response.status === 401) {
			response = await send(path, init, await options.tokens.accessToken({ forceRefresh: true }));
		}
		if (!response.ok) throw await apiErrorFromResponse(response, now());
		return response;
	};
}
