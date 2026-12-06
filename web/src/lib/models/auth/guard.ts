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

/** The admin screens (`/admin` and below): the only routes whose token carries `rustdrive:admin`. */
export function isAdminPath(pathname: string): boolean {
	return /^\/admin(?:\/|$)/.test(pathname);
}

/** What the current session is: signed in at all, and whether its token holds `rustdrive:admin`. */
export interface SessionState {
	signedIn: boolean;
	admin: boolean;
}

export type GuardDecision = { kind: 'allow' } | { kind: 'sign-in'; returnTo: string; admin: boolean };

/**
 * Decides whether a route may render or needs a sign-in first. Admin routes need an admin-scoped
 * session and every other route a session without that scope, so the everyday token never holds
 * `rustdrive:admin` and the admin token is only in memory while an admin screen is open.
 */
export function guardRoute(url: URL, session: SessionState): GuardDecision {
	if (PUBLIC_ROUTES.includes(url.pathname) || isPublicLinkPath(url.pathname)) return { kind: 'allow' };
	const admin = isAdminPath(url.pathname);
	if (session.signedIn && session.admin === admin) return { kind: 'allow' };
	return { kind: 'sign-in', returnTo: url.pathname + url.search + url.hash, admin };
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
