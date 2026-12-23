/** The signed-in user, from the ID token claims. Never holds a token. */
export interface User {
	subject: string;
	displayName: string;
	email?: string;
	/** An address the content security policy lets the page load (see picture.ts). */
	picture?: string;
}

/** Hands out a valid access token; refreshes it when needed. */
export interface TokenSource {
	/**
	 * Returns a valid access token, refreshing it first when it is about to expire or when
	 * `forceRefresh` is set (after the API answered 401). Throws SessionExpiredError when the
	 * session cannot be renewed.
	 */
	accessToken(options?: { forceRefresh?: boolean }): Promise<string>;
}

export interface AuthService extends TokenSource {
	readonly user: User | null;
	isSignedIn(): boolean;
	/** Whether the session's token was asked for with `rustdrive:admin` (the admin screens). */
	hasAdminScope(): boolean;
	/**
	 * Starts the authorization code + PKCE flow; navigates away to Pyloros. `admin` adds the
	 * `rustdrive:admin` scope. A session already held is dropped and its refresh token revoked.
	 */
	signIn(returnTo: string, options?: { admin?: boolean }): Promise<void>;
	/**
	 * Finishes the flow on the callback URL. Returns the route to go back to, or null when the
	 * callback is this tab's own sign-in reloaded after its code was taken: then a new sign-in to
	 * the same route has started and the page is navigating away.
	 * Throws SignInError when the user cancelled, the state does not match or the exchange failed.
	 */
	completeSignIn(callbackUrl: URL): Promise<string | null>;
	/** Forgets the session, revokes the refresh token and ends the Pyloros session. */
	signOut(): Promise<void>;
}

export type SignInFailure = 'cancelled' | 'state_mismatch' | 'failed';

export class SignInError extends Error {
	override name = 'SignInError';
	readonly reason: SignInFailure;

	constructor(reason: SignInFailure, options?: { cause?: unknown }) {
		super(`sign-in ${reason}`, options);
		this.reason = reason;
	}
}

/** The session is gone (refresh token revoked or expired); the user must sign in again. */
export class SessionExpiredError extends Error {
	override name = 'SessionExpiredError';

	constructor(options?: { cause?: unknown }) {
		super('session expired', options);
	}
}
