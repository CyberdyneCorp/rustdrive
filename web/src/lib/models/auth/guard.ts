/** Routes reachable without a session. */
export const PUBLIC_ROUTES: readonly string[] = ['/auth/callback', '/signed-out'];

export const CALLBACK_PATH = '/auth/callback';
export const SIGNED_OUT_PATH = '/signed-out';

/**
 * Share-link and file-request pages (`/s/{token}`, `/r/{token}` and anything below them):
 * reachable without a session and rendered outside the signed-in app shell, so they never start a
 * sign-in or show the session bar.
 */
export function isPublicLinkPath(pathname: string): boolean {
	return /^\/[sr]\/[^/]+(?:\/|$)/.test(pathname);
}

export type GuardDecision = { kind: 'allow' } | { kind: 'sign-in'; returnTo: string };

/** Decides whether a route may render or needs a sign-in first. */
export function guardRoute(url: URL, signedIn: boolean): GuardDecision {
	if (signedIn || PUBLIC_ROUTES.includes(url.pathname) || isPublicLinkPath(url.pathname)) {
		return { kind: 'allow' };
	}
	return { kind: 'sign-in', returnTo: url.pathname + url.search + url.hash };
}

/**
 * Keeps a post-sign-in destination on this origin: only absolute paths are accepted, so
 * `//evil.example` or `https://evil.example` fall back to `/`. Never returns to the callback.
 */
export function safeReturnTo(candidate: string | null | undefined): string {
	if (!candidate || !candidate.startsWith('/') || candidate.startsWith('//') || candidate.includes('\\')) {
		return '/';
	}
	const url = new URL(candidate, 'http://app.invalid');
	if (url.origin !== 'http://app.invalid' || url.pathname === CALLBACK_PATH) return '/';
	return url.pathname + url.search + url.hash;
}
