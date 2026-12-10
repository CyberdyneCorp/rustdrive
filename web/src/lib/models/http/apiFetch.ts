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
 * replica answers a request that wrote with `e{epoch}:{lsn}`: the tenant's placement epoch and the
 * primary's WAL position, `XXXXXXXX/XXXXXXXX` in hex (`e2:16/B374D848`). A token without an epoch
 * (a phase-7 server's) is epoch 1.
 */
export const CONSISTENCY_HEADER = 'X-Rustdrive-Consistency';

const TOKEN = /^(?:e([1-9][0-9]{0,18}):)?([0-9A-Fa-f]{1,8})\/([0-9A-Fa-f]{1,8})$/;
const MAX_EPOCH = 2n ** 63n - 1n;

/** A token as `[epoch, position]`, compared in that order, or `null` for anything else. */
type Order = [bigint, bigint];

function tokenOrder(token: string): Order | null {
	const match = TOKEN.exec(token);
	if (!match) return null;
	const epoch = BigInt(match[1] ?? '1');
	if (epoch > MAX_EPOCH) return null;
	return [epoch, (BigInt(`0x${match[2]!}`) << 32n) | BigInt(`0x${match[3]!}`)];
}

/**
 * The latest consistency token seen, kept per `ApiFetch` (one per tab). Responses can arrive out
 * of order, and an older token would weaken the next read, so only a later one replaces it: a
 * later placement epoch (the tenant moved; positions of different shards do not compare), or a
 * later position on the same placement. Tokens are echoed as received.
 */
export class ConsistencyToken {
	#token: string | null = null;
	#order: Order | null = null;

	get current(): string | null {
		return this.#token;
	}

	observe(response: Response): void {
		const token = response.headers.get(CONSISTENCY_HEADER);
		if (token !== null) this.offer(token);
	}

	/** Keeps `token` if it is later than the current one; ignores anything else. */
	offer(token: string): void {
		const order = tokenOrder(token);
		if (order === null || !this.#isLater(order)) return;
		this.#token = token;
		this.#order = order;
	}

	#isLater([epoch, position]: Order): boolean {
		if (this.#order === null) return true;
		const [currentEpoch, currentPosition] = this.#order;
		return epoch > currentEpoch || (epoch === currentEpoch && position > currentPosition);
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
