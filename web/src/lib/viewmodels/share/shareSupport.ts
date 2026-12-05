import { ApiError } from '$lib/models/problem';

/**
 * The message of a 409 answer, or null for any other failure. A sharing conflict (the last owner,
 * an inherited grant changed on the wrong node) is the user's to resolve, so the screen shows the
 * server's explanation (`detail`, falling back to `title`) instead of the generic error panel.
 */
export function conflictMessage(error: unknown): string | null {
	if (!(error instanceof ApiError) || error.status !== 409) return null;
	return error.problem.detail ?? error.problem.title;
}

/** Writes text to the system clipboard. */
export interface Clipboard {
	writeText(text: string): Promise<void>;
}

/** A URL the API answered with, made absolute against the app's origin when it is a path. */
export function absoluteUrl(url: string, origin: string): string {
	return new URL(url, origin).href;
}
