import type { AuthService, User } from '$lib/models/auth/AuthService';
import { guardRoute, isAdminPath } from '$lib/models/auth/guard';
import { ErrorPresenterVM, type Timers } from './ErrorPresenterVM.svelte';

/** The product permissions of the caller (`GET /v1/me`), loaded once per session. */
export type LoadPermissions = () => Promise<readonly string[]>;

/**
 * The app shell: loads the services, guards every route (a visitor without a session is sent to
 * Pyloros and comes back to the requested route; entering or leaving `/admin` signs in again
 * with or without `rustdrive:admin`), and exposes the signed-in user, the
 * permissions that decide which navigation links show, and sign-out.
 */
export class ShellVM {
	/** True once the current route may render. */
	ready = $state(false);
	user = $state<User | null>(null);
	/** The caller's product permissions; empty until loaded, and if loading them failed. */
	permissions = $state<readonly string[]>([]);
	readonly errors: ErrorPresenterVM;

	readonly #loadAuth: () => Promise<AuthService>;
	readonly #loadPermissions: LoadPermissions | undefined;
	#auth: AuthService | null = null;
	#url: URL | null = null;
	#permissionsLoaded = false;

	constructor(loadAuth: () => Promise<AuthService>, timers?: Timers, loadPermissions?: LoadPermissions) {
		this.#loadAuth = loadAuth;
		this.#loadPermissions = loadPermissions;
		this.errors = new ErrorPresenterVM(timers);
	}

	/** Whether the caller holds `permission`, e.g. `drive.webhooks.manage`. */
	holds(permission: string): boolean {
		return this.permissions.includes(permission);
	}

	/** Called on every navigation. */
	async open(url: URL): Promise<void> {
		this.#url = url;
		const auth = this.#auth ?? (await this.errors.run(this.#loadAuth));
		if (!auth) return;
		this.#auth = auth;
		const decision = guardRoute(url, { signedIn: auth.isSignedIn(), admin: auth.hasAdminScope() });
		if (decision.kind === 'sign-in') {
			this.ready = false;
			await this.errors.run(() => auth.signIn(decision.returnTo, { admin: decision.admin }));
			return;
		}
		this.user = auth.user;
		this.ready = true;
		if (auth.isSignedIn()) await this.#loadPermissionsOnce();
	}

	/** A failure only hides links: the routes check permissions again, as the API does. */
	async #loadPermissionsOnce(): Promise<void> {
		if (this.#permissionsLoaded || !this.#loadPermissions) return;
		this.#permissionsLoaded = true;
		try {
			this.permissions = await this.#loadPermissions();
		} catch {
			this.#permissionsLoaded = false;
		}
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
		const returnTo = url.pathname + url.search + url.hash;
		await this.errors.run(() => auth.signIn(returnTo, { admin: isAdminPath(url.pathname) }));
	}

	async signOut(): Promise<void> {
		const auth = this.#auth;
		if (!auth) return;
		this.user = null;
		this.ready = false;
		this.permissions = [];
		this.#permissionsLoaded = false;
		await this.errors.run(() => auth.signOut());
	}
}
