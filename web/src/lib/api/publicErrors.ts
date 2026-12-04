import type { PresentedError } from '$lib/viewmodels/presentError';
import type { PublicScope } from './public';

/**
 * What a public page shows when its token does not resolve. It starts from the app's error
 * presenter (`presentError`, which only exposes the problem `title`) and replaces the title for
 * the statuses a token answers with, so the visitor reads the same message whatever the server's
 * wording, and an unknown token reads like any other missing link.
 */
export type PublicFailureKind = 'not-found' | 'gone' | 'rate-limited' | 'other';

export interface PublicFailure extends PresentedError {
	kind: PublicFailureKind;
}

export const PUBLIC_FAILURE_TITLES: Record<PublicScope, Record<Exclude<PublicFailureKind, 'other'>, string>> = {
	s: {
		'not-found': 'This link does not exist. Check that you copied all of it.',
		gone: 'This link is no longer available. It has expired or was turned off.',
		'rate-limited': 'Too many attempts. Wait a moment, then try again.'
	},
	r: {
		'not-found': 'This file request does not exist. Check that you copied all of the link.',
		gone: 'This file request is closed or has expired. It no longer accepts files.',
		'rate-limited': 'Too many uploads from here. Wait a moment, then try again.'
	}
};

function kindOf(status: number | undefined): PublicFailureKind {
	switch (status) {
		case 404:
			return 'not-found';
		case 410:
			return 'gone';
		case 429:
			return 'rate-limited';
		default:
			return 'other';
	}
}

export function presentPublicFailure(scope: PublicScope, error: PresentedError): PublicFailure {
	const kind = kindOf(error.status);
	if (kind === 'other') return { ...error, kind };
	// 404 and 410 are final; 429 keeps the presenter's retry and its Retry-After delay.
	return { ...error, kind, title: PUBLIC_FAILURE_TITLES[scope][kind], retryable: kind === 'rate-limited' };
}
