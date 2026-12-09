import type { TokenSource } from '../auth/AuthService';
import { apiErrorFromResponse } from '../problem';

export type ApiFetch = (path: string, init?: RequestInit) => Promise<Response>;

export interface ApiFetchOptions {
	baseUrl: string;
	tokens: TokenSource;
	fetch?: typeof fetch;
	now?: () => number;
	/** The token to echo; pass one to also feed it tokens from elsewhere (the change stream). */
	consistency?: ConsistencyToken;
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

/**
 * The read-your-writes token (docs/api/conventions.md, "Consistency tokens"). A server with a read
 * replica answers a request that wrote with the primary's WAL position, `XXXXXXXX/XXXXXXXX` in hex.
 */
export const CONSISTENCY_HEADER = 'X-Rustdrive-Consistency';

const WAL_POSITION = /^([0-9A-Fa-f]{1,8})\/([0-9A-Fa-f]{1,8})$/;

/** A WAL position as `[high, low]`, or `null` for anything else. */
function walPosition(token: string): [number, number] | null {
	const match = WAL_POSITION.exec(token);
	return match ? [parseInt(match[1]!, 16), parseInt(match[2]!, 16)] : null;
}

/**
 * The greatest consistency token seen, kept per `ApiFetch` (one per tab). Responses can arrive out
 * of order, and an older token would weaken the next read, so only a later position replaces it.
 */
export class ConsistencyToken {
	#token: string | null = null;
	#position: [number, number] | null = null;

	get current(): string | null {
		return this.#token;
	}

	observe(response: Response): void {
		const token = response.headers.get(CONSISTENCY_HEADER);
		if (token !== null) this.offer(token);
	}

	/** Keeps `token` if it is a later position than the current one; ignores anything else. */
	offer(token: string): void {
		const position = walPosition(token);
		if (position === null || !this.#isLater(position)) return;
		this.#token = token;
		this.#position = position;
	}

	#isLater([high, low]: [number, number]): boolean {
		if (this.#position === null) return true;
		const [currentHigh, currentLow] = this.#position;
		return high > currentHigh || (high === currentHigh && low > currentLow);
	}
}

/** A stream body is consumed by the first send, so such a request cannot be replayed. */
function isReplayable(init: RequestInit | undefined): boolean {
	return !(init?.body instanceof ReadableStream);
}

/**
 * Fetch for the Rustdrive API: sends the in-memory access token as a bearer token, renews it once
 * on 401, echoes the greatest consistency token received, and turns any non-2xx response into an
 * ApiError. Network failures reject with the
 * underlying TypeError; an unrenewable session rejects with SessionExpiredError.
 *
 * The 401 retry re-sends `init`. A ReadableStream body cannot be re-sent, so such a request is not
 * retried and its 401 surfaces as an ApiError; pass a Blob, ArrayBuffer or string to get the retry.
 */
export function createApiFetch(options: ApiFetchOptions): ApiFetch {
	const fetchFn = options.fetch ?? globalThis.fetch.bind(globalThis);
	const now = options.now ?? Date.now;
	const consistency = options.consistency ?? new ConsistencyToken();

	const send = async (url: URL, init: RequestInit | undefined, token: string) => {
		const headers = new Headers(init?.headers);
		headers.set('Authorization', `Bearer ${token}`);
		if (consistency.current !== null) headers.set(CONSISTENCY_HEADER, consistency.current);
		const response = await fetchFn(url, { ...init, headers });
		consistency.observe(response);
		return response;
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
