/** An RFC 9457 problem details body as Rustdrive sends it (see the api-conventions spec). */
export interface Problem {
	type?: string;
	title: string;
	status: number;
	/** Stable machine-readable code, such as `not_found` or `name_conflict`. */
	code?: string;
	detail?: string;
	/** `invalid_mention`: the mentioned users who cannot read the file. */
	users?: string[];
	/** `invalid_query`: the character (Unicode code point) offset in `q` the error starts at. */
	offset?: number;
}

/** A non-2xx API response, parsed. */
export class ApiError extends Error {
	override name = 'ApiError';

	readonly problem: Problem;
	/** Seconds to wait before retrying, from the `Retry-After` header. */
	readonly retryAfterSeconds: number | undefined;
	/**
	 * The problem body as sent, with its extension members (`violations`, `offset`, `users`);
	 * empty when the response had no JSON body.
	 */
	readonly body: Readonly<Record<string, unknown>>;

	constructor(problem: Problem, retryAfterSeconds?: number, body: Record<string, unknown> = {}) {
		super(`${problem.status} ${problem.title}`);
		this.problem = problem;
		this.retryAfterSeconds = retryAfterSeconds;
		this.body = body;
	}

	get status(): number {
		return this.problem.status;
	}
}

const FALLBACK_TITLES: Record<number, string> = {
	400: 'The request was not valid.',
	401: 'You are not signed in.',
	403: 'You do not have permission to do that.',
	404: 'Not found.',
	409: 'That conflicts with the current state.',
	413: 'That is too large.',
	429: 'Too many requests.',
	503: 'The service is temporarily unavailable.'
};

function fallbackTitle(status: number): string {
	return FALLBACK_TITLES[status] ?? (status >= 500 ? 'The server ran into a problem.' : 'The request failed.');
}

/**
 * Parses `Retry-After` (delta-seconds or an HTTP date) into whole seconds from `now`.
 * Returns undefined when the header is absent or unparsable.
 */
export function parseRetryAfter(header: string | null, now: number): number | undefined {
	if (header === null || header.trim() === '') return undefined;
	const value = header.trim();
	if (/^\d+$/.test(value)) return Number(value);
	// An HTTP date always names a weekday and month; this rejects "-5" and similar.
	if (!/[a-z]/i.test(value)) return undefined;
	const date = Date.parse(value);
	if (Number.isNaN(date)) return undefined;
	return Math.max(0, Math.ceil((date - now) / 1000));
}

async function readProblemBody(response: Response): Promise<Record<string, unknown>> {
	const type = response.headers.get('content-type') ?? '';
	if (!type.includes('json')) return {};
	try {
		const body: unknown = await response.json();
		return typeof body === 'object' && body !== null && !Array.isArray(body) ? (body as Record<string, unknown>) : {};
	} catch {
		return {};
	}
}

function stringList(value: unknown): string[] | undefined {
	return Array.isArray(value) && value.every((item) => typeof item === 'string') ? value : undefined;
}

function offsetOf(value: unknown): number | undefined {
	return Number.isSafeInteger(value) && (value as number) >= 0 ? (value as number) : undefined;
}

function nonEmpty(value: unknown): string | undefined {
	return typeof value === 'string' && value.trim() !== '' ? value : undefined;
}

/** Builds an ApiError from a failed response, falling back to a generic title per status. */
export async function apiErrorFromResponse(response: Response, now = Date.now()): Promise<ApiError> {
	const body = await readProblemBody(response);
	const problem: Problem = {
		type: nonEmpty(body.type),
		title: nonEmpty(body.title) ?? fallbackTitle(response.status),
		status: response.status,
		code: nonEmpty(body.code),
		detail: nonEmpty(body.detail),
		offset: offsetOf(body.offset)
	};
	const users = stringList(body.users);
	if (users) problem.users = users;
	return new ApiError(problem, parseRetryAfter(response.headers.get('retry-after'), now), body);
}
