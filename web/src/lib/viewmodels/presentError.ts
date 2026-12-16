import { SessionExpiredError } from '$lib/models/auth/AuthService';
import { ApiError } from '$lib/models/problem';

/**
 * What a screen shows for a failed action: the problem `title`, or this app's own wording for a
 * code whose title says too little. Never the `detail`.
 */
export interface PresentedError {
	title: string;
	status?: number;
	code?: string;
	/** Transient failures (network, 408, 429, 5xx but 507) offer a retry. */
	retryable: boolean;
	/** Seconds the server asked to wait before a retry (`Retry-After`). */
	retryAfterSeconds?: number;
	/** The session ended; the screen should send the user to sign-in instead of retrying. */
	signInRequired: boolean;
}

const RETRYABLE_STATUSES = new Set([408, 429]);

export const NETWORK_ERROR_TITLE = 'Could not reach Rustdrive. Check your connection.';
export const SESSION_EXPIRED_TITLE = 'Your session has ended. Sign in again.';
export const UNEXPECTED_ERROR_TITLE = 'Something went wrong.';
/**
 * 409 `retained`: a permanent delete or a version delete the retention rules refuse. It names no
 * rule: which one keeps the content is not for whoever deletes it to learn (retention R6).
 */
export const RETAINED_TITLE = "This content is kept by your organization's retention rules. It was not deleted.";

const TITLES_BY_CODE: Readonly<Record<string, string>> = { retained: RETAINED_TITLE };

/** 507 `quota_exceeded`: retrying cannot help until the usage or the limit changes. */
const INSUFFICIENT_STORAGE = 507;

function isRetryableStatus(status: number): boolean {
	if (status === INSUFFICIENT_STORAGE) return false;
	return status >= 500 || RETRYABLE_STATUSES.has(status);
}

function fromApiError(error: ApiError): PresentedError {
	return {
		title: TITLES_BY_CODE[error.problem.code ?? ''] ?? error.problem.title,
		status: error.status,
		code: error.problem.code,
		retryable: isRetryableStatus(error.status),
		retryAfterSeconds: error.retryAfterSeconds,
		// A 401 that survived the forced token refresh: only a new sign-in can help.
		signInRequired: error.status === 401
	};
}

/** Maps anything an action can throw to what the user sees; never exposes `detail` or stacks. */
export function presentError(error: unknown): PresentedError {
	if (error instanceof ApiError) return fromApiError(error);
	if (error instanceof SessionExpiredError) {
		return { title: SESSION_EXPIRED_TITLE, retryable: false, signInRequired: true };
	}
	// fetch rejects with a TypeError when the request never got a response.
	if (error instanceof TypeError) {
		return { title: NETWORK_ERROR_TITLE, retryable: true, signInRequired: false };
	}
	return { title: UNEXPECTED_ERROR_TITLE, retryable: false, signInRequired: false };
}
