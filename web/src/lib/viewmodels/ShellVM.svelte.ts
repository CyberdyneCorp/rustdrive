import type { AuthService, User } from '$lib/models/auth/AuthService';
import { guardRoute } from '$lib/models/auth/guard';
import { ErrorPresenterVM, type Timers } from './ErrorPresenterVM.svelte';

/**
 * The app shell: loads the services, guards every route (a visitor without a session is sent to
 * Pyloros and comes back to the requested route), and exposes the signed-in user and sign-out.
 */
export class ShellVM {
	/** True once the current route may render. */
	ready = $state(false);
	user = $state<User | null>(null);
	readonly errors: ErrorPresenterVM;

	readonly #loadAuth: () => Promise<AuthService>;
	#auth: AuthService | null = null;
	#url: URL | null = null;

	constructor(loadAuth: () => Promise<AuthService>, timers?: Timers) {
		this.#loadAuth = loadAuth;
		this.errors = new ErrorPresenterVM(timers);
	}

	/** Called on every navigation. */
	async open(url: URL): Promise<void> {
		this.#url = url;
		const auth = this.#auth ?? (await this.errors.run(this.#loadAuth));
		if (!auth) return;
		this.#auth = auth;
		const decision = guardRoute(url, auth.isSignedIn());
		if (decision.kind === 'sign-in') {
			this.ready = false;
			await this.errors.run(() => auth.signIn(decision.returnTo));
			return;
		}
		this.user = auth.user;
		this.ready = true;
	}

	/** Retries whichever step failed (loading the services or starting the sign-in). */
	async retry(): Promise<void> {
		if (this.errors.canRetry && this.#url) await this.open(this.#url);
	}

	/** After the session ended: sign in again and come back here. */
	async signInAgain(): Promise<void> {
		const auth = this.#auth;
		const url = this.#url;
		if (!auth || !url) return;
		await this.errors.run(() => auth.signIn(url.pathname + url.search + url.hash));
	}

	async signOut(): Promise<void> {
		const auth = this.#auth;
		if (!auth) return;
		this.user = null;
		this.ready = false;
		await this.errors.run(() => auth.signOut());
	}
}
