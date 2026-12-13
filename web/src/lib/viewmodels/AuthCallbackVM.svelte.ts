import { SignInError, type AuthService } from '$lib/models/auth/AuthService';

export const SIGN_IN_MESSAGES = {
	cancelled: 'Sign-in was cancelled.',
	state_mismatch: 'This sign-in response does not belong to this browser tab. Please sign in again.',
	failed: 'Sign-in failed. Please try again.'
} as const;

/** The `/auth/callback` screen: finishes the PKCE flow or explains why it failed. */
export class AuthCallbackVM {
	/** Set when sign-in failed; no token is kept in that case. */
	failure = $state<string | null>(null);

	readonly #auth: AuthService;
	readonly #navigate: (path: string) => Promise<void> | void;

	constructor(auth: AuthService, navigate: (path: string) => Promise<void> | void) {
		this.#auth = auth;
		this.#navigate = navigate;
	}

	async complete(callbackUrl: URL): Promise<void> {
		let returnTo: string | null;
		try {
			returnTo = await this.#auth.completeSignIn(callbackUrl);
		} catch (error) {
			this.failure = SIGN_IN_MESSAGES[error instanceof SignInError ? error.reason : 'failed'];
			return;
		}
		// null: a new sign-in to the same route has started and the page is leaving.
		if (returnTo !== null) await this.#navigate(returnTo);
	}

	signInAgain(): Promise<void> {
		return this.#auth.signIn('/');
	}
}
