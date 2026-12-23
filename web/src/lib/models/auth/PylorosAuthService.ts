import * as oauth from 'oauth4webapi';
import {
	SessionExpiredError,
	SignInError,
	type AuthService,
	type User
} from './AuthService';
import { safeReturnTo } from './guard';
import { pictureUrl } from './picture';
import type { SignInTransaction, TransactionStore } from './transactionStore';

/**
 * Scopes the web app asks for: the set deploy/pyloros/login.py uses, whose tokens carry the
 * `org_roles` claim the API reads. `offline_access` yields the rotating refresh token.
 */
export const DEFAULT_SCOPE =
	'openid profile email roles offline_access rustdrive:read rustdrive:write rustdrive:share';

/**
 * Added only for the admin screens (`/admin/*`, see guard.ts): the everyday token never carries
 * it, so it neither widens what non-admin screens see nor sits in memory for the whole session.
 */
export const ADMIN_SCOPE = 'rustdrive:admin';

/** Refresh this long before the access token expires, so a request never carries a stale one. */
const EXPIRY_MARGIN_MS = 30_000;
/** Used when the token response has no `expires_in`. */
const DEFAULT_LIFETIME_S = 300;

export interface PylorosAuthOptions {
	issuer: string;
	clientId: string;
	redirectUri: string;
	postLogoutRedirectUri: string;
	scope?: string;
	navigate: (url: string) => void;
	transactions: TransactionStore;
	fetch?: typeof fetch;
	now?: () => number;
}

/** Tokens live only in this object, in memory; nothing here is ever written to storage. */
interface Session {
	accessToken: string;
	/** Asked for with `rustdrive:admin`; kept across refreshes, which keep the granted scope. */
	admin: boolean;
	refreshToken?: string;
	idToken?: string;
	expiresAt: number;
	user: User;
}

interface HttpOptions {
	[oauth.customFetch]: (
		url: string,
		options: oauth.CustomFetchOptions<'GET' | 'POST', URLSearchParams | undefined>
	) => Promise<Response>;
	[oauth.allowInsecureRequests]: boolean;
}

function isLoopbackHttp(url: URL): boolean {
	return url.protocol === 'http:' && ['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname);
}

function userFromClaims(claims: oauth.IDToken): User {
	const name = typeof claims.name === 'string' && claims.name !== '' ? claims.name : undefined;
	const email = typeof claims.email === 'string' && claims.email !== '' ? claims.email : undefined;
	return { subject: claims.sub, displayName: name ?? email ?? claims.sub, email, picture: pictureUrl(claims.picture) };
}

/** A request that never got an answer: the page was left, or the network is down. */
function unanswered(error: unknown): boolean {
	const failure = error instanceof SignInError ? error.cause : error;
	return failure instanceof TypeError || (failure instanceof DOMException && failure.name === 'AbortError');
}

/** AuthService against Pyloros: authorization code + PKCE as a public client (oauth4webapi). */
export class PylorosAuthService implements AuthService {
	readonly #options: PylorosAuthOptions;
	readonly #client: oauth.Client;
	readonly #http: HttpOptions;
	readonly #now: () => number;
	#server: Promise<oauth.AuthorizationServer> | null = null;
	#session: Session | null = null;
	#refreshing: Promise<string> | null = null;

	constructor(options: PylorosAuthOptions) {
		this.#options = options;
		this.#client = { client_id: options.clientId };
		this.#now = options.now ?? Date.now;
		const fetchFn = options.fetch ?? globalThis.fetch.bind(globalThis);
		this.#http = {
			[oauth.customFetch]: (url, init) => fetchFn(url, init),
			// Only the dev issuer (http on loopback) may skip the https requirement.
			[oauth.allowInsecureRequests]: isLoopbackHttp(new URL(options.issuer))
		};
	}

	get user(): User | null {
		return this.#session?.user ?? null;
	}

	isSignedIn(): boolean {
		return this.#session !== null;
	}

	hasAdminScope(): boolean {
		return this.#session?.admin ?? false;
	}

	async signIn(returnTo: string, options: { admin?: boolean } = {}): Promise<void> {
		const server = await this.#discover();
		if (!server.authorization_endpoint) throw new Error('Pyloros has no authorization endpoint');
		await this.#dropSession(server);
		const admin = options.admin ?? false;
		const transaction = {
			state: oauth.generateRandomState(),
			nonce: oauth.generateRandomNonce(),
			codeVerifier: oauth.generateRandomCodeVerifier(),
			returnTo: safeReturnTo(returnTo),
			admin
		};
		const scope = this.#options.scope ?? DEFAULT_SCOPE;
		const url = new URL(server.authorization_endpoint);
		url.search = new URLSearchParams({
			client_id: this.#options.clientId,
			redirect_uri: this.#options.redirectUri,
			response_type: 'code',
			scope: admin ? `${scope} ${ADMIN_SCOPE}` : scope,
			state: transaction.state,
			nonce: transaction.nonce,
			code_challenge: await oauth.calculatePKCECodeChallenge(transaction.codeVerifier),
			code_challenge_method: 'S256'
		}).toString();
		this.#options.transactions.save(transaction);
		this.#options.navigate(url.href);
	}

	async completeSignIn(callbackUrl: URL): Promise<string | null> {
		const { transactions } = this.#options;
		const transaction = transactions.take();
		const state = callbackUrl.searchParams.get('state');
		if (!transaction) return this.#restartSpent(state);
		if (state !== transaction.state) throw new SignInError('state_mismatch');
		transactions.markSpent({ state, returnTo: transaction.returnTo, admin: transaction.admin });
		try {
			const returnTo = await this.#exchange(callbackUrl, transaction);
			transactions.takeSpent();
			return returnTo;
		} catch (error) {
			// Kept when a request got no answer: leaving the page aborts it, and this still runs
			// before the reloaded page looks for it. Forgotten once Pyloros answered.
			if (!unanswered(error)) transactions.takeSpent();
			throw error;
		}
	}

	/**
	 * The callback was reloaded after its first load took the code (the page was left during the
	 * exchange). The code is never sent again: a new sign-in to the same route starts instead.
	 * Any other callback with no pending sign-in (another tab's, a forged one) is refused.
	 */
	async #restartSpent(state: string | null): Promise<null> {
		const spent = this.#options.transactions.takeSpent();
		if (!spent || state !== spent.state) throw new SignInError('state_mismatch');
		await this.signIn(spent.returnTo, { admin: spent.admin ?? false });
		return null;
	}

	async #exchange(callbackUrl: URL, transaction: SignInTransaction): Promise<string> {
		const server = await this.#discover();
		const params = this.#validateCallback(server, callbackUrl, transaction.state);
		try {
			const response = await oauth.authorizationCodeGrantRequest(
				server,
				this.#client,
				oauth.None(),
				params,
				this.#options.redirectUri,
				transaction.codeVerifier,
				this.#http
			);
			const result = await oauth.processAuthorizationCodeResponse(server, this.#client, response, {
				expectedNonce: transaction.nonce,
				requireIdToken: true
			});
			this.#session = this.#sessionFrom(result, { admin: transaction.admin ?? false });
		} catch (error) {
			throw new SignInError('failed', { cause: error });
		}
		return transaction.returnTo;
	}

	accessToken(options: { forceRefresh?: boolean } = {}): Promise<string> {
		const session = this.#session;
		if (!session) return Promise.reject(new SessionExpiredError());
		if (!options.forceRefresh && this.#now() < session.expiresAt - EXPIRY_MARGIN_MS) {
			return Promise.resolve(session.accessToken);
		}
		// One refresh at a time: the refresh token rotates, so a second use would be rejected.
		this.#refreshing ??= this.#refresh(session).finally(() => {
			this.#refreshing = null;
		});
		return this.#refreshing;
	}

	/** Switching scope: the session in memory is replaced, so its refresh token is revoked first. */
	async #dropSession(server: oauth.AuthorizationServer): Promise<void> {
		const session = this.#session;
		this.#session = null;
		if (session?.refreshToken) await this.#revoke(server, session.refreshToken);
	}

	async signOut(): Promise<void> {
		const session = this.#session;
		this.#session = null;
		const server = await this.#discover().catch(() => null);
		if (server && session?.refreshToken) await this.#revoke(server, session.refreshToken);
		this.#options.navigate(this.#logoutUrl(server, session));
	}

	#discover(): Promise<oauth.AuthorizationServer> {
		this.#server ??= this.#fetchDiscovery().catch((error: unknown) => {
			this.#server = null; // retry discovery next time instead of caching the failure
			throw error;
		});
		return this.#server;
	}

	async #fetchDiscovery(): Promise<oauth.AuthorizationServer> {
		const issuer = new URL(this.#options.issuer);
		const response = await oauth.discoveryRequest(issuer, { ...this.#http, algorithm: 'oidc' });
		return oauth.processDiscoveryResponse(issuer, response);
	}

	#validateCallback(server: oauth.AuthorizationServer, url: URL, state: string): URLSearchParams {
		try {
			return oauth.validateAuthResponse(server, this.#client, url, state);
		} catch (error) {
			const cancelled =
				error instanceof oauth.AuthorizationResponseError && error.error === 'access_denied';
			throw new SignInError(cancelled ? 'cancelled' : 'failed', { cause: error });
		}
	}

	async #refresh(session: Session): Promise<string> {
		if (!session.refreshToken) return this.#expire(session);
		const server = await this.#discover();
		let result: oauth.TokenEndpointResponse;
		try {
			const response = await oauth.refreshTokenGrantRequest(
				server,
				this.#client,
				oauth.None(),
				session.refreshToken,
				this.#http
			);
			result = await oauth.processRefreshTokenResponse(server, this.#client, response);
		} catch (error) {
			// Pyloros answered with an OAuth error (revoked, reused or expired refresh token).
			// Anything else, such as a network failure, leaves the session for a later retry.
			if (error instanceof oauth.ResponseBodyError) return this.#expire(session, error);
			throw error;
		}
		if (this.#session !== session) throw new SessionExpiredError(); // signed out meanwhile
		this.#session = this.#sessionFrom(result, session);
		return this.#session.accessToken;
	}

	#expire(session: Session, cause?: unknown): never {
		if (this.#session === session) this.#session = null;
		throw new SessionExpiredError({ cause });
	}

	#sessionFrom(result: oauth.TokenEndpointResponse, previous: Pick<Session, 'admin'> & Partial<Session>): Session {
		const claims = oauth.getValidatedIdTokenClaims(result);
		const user = claims ? userFromClaims(claims) : previous.user;
		if (!user) throw new Error('token response has no ID token');
		return {
			accessToken: result.access_token,
			admin: previous.admin,
			// Pyloros rotates refresh tokens: always keep the newest one.
			refreshToken: result.refresh_token ?? previous.refreshToken,
			idToken: result.id_token ?? previous.idToken,
			expiresAt: this.#now() + (result.expires_in ?? DEFAULT_LIFETIME_S) * 1000,
			user
		};
	}

	async #revoke(server: oauth.AuthorizationServer, refreshToken: string): Promise<void> {
		if (!server.revocation_endpoint) return;
		try {
			const response = await oauth.revocationRequest(
				server,
				this.#client,
				oauth.None(),
				refreshToken,
				this.#http
			);
			await oauth.processRevocationResponse(response);
		} catch {
			// Best effort: the session is already gone from memory, and the token expires anyway.
		}
	}

	#logoutUrl(server: oauth.AuthorizationServer | null, session: Session | null): string {
		if (!server?.end_session_endpoint) return this.#options.postLogoutRedirectUri;
		const url = new URL(server.end_session_endpoint);
		url.searchParams.set('client_id', this.#options.clientId);
		url.searchParams.set('post_logout_redirect_uri', this.#options.postLogoutRedirectUri);
		if (session?.idToken) url.searchParams.set('id_token_hint', session.idToken);
		return url.href;
	}
}
