import { ApiError } from '../problem';

/**
 * The reason an upload hook gave for refusing an upload, read from the 422 `hook_rejected`
 * problem of a simple upload or of the completing tus `PATCH`; null for any other failure. The
 * server has already removed control characters and capped it at 1 KiB. A hook that failed closed
 * gives the server's generic reason; a body without one falls back to the problem title.
 */
export function hookRejectionReason(error: unknown): string | null {
	if (!(error instanceof ApiError) || error.problem.code !== 'hook_rejected') return null;
	const reason = error.body.reason;
	return typeof reason === 'string' && reason.trim() !== '' ? reason : error.problem.title;
}
