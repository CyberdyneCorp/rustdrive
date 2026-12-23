/**
 * An in-process stand-in for Pyloros' OAuth endpoints, for view-model tests (through its `fetch`)
 * and for Playwright (tests/e2e/fake-issuer.ts serves it over HTTP).
 *
 * It implements just what the web client uses: discovery, authorization code with PKCE (S256),
 * refresh-token rotation (a used or revoked refresh token is rejected with `invalid_grant`),
 * revocation and the end-session endpoint. ID tokens are real RS256 JWTs.
 *
 * Self-contained on purpose: Node runs this file directly (type stripping), so it has no
 * relative imports and uses only erasable TypeScript syntax.
 */

export interface FakeUser {
	sub: string;
	name?: string;
	email?: string;
	picture?: string;
}

export interface FakePylorosOptions {
	issuer: string;
	clientId: string;
	redirectUris: string[];
	user: FakeUser;
	accessTokenTtlSeconds?: number;
}

interface PendingCode {
	redirectUri: string;
	challenge: string;
	nonce: string | undefined;
	scope: string;
}

interface TokenSet {
	access_token: string;
	refresh_token: string;
	id_token: string;
	token_type: 'Bearer';
	expires_in: number;
	scope: string;
}

type Handler = (request: Request, url: URL) => Promise<Response>;

const encoder = new TextEncoder();

function base64url(bytes: Uint8Array): string {
	let binary = '';
	for (const byte of bytes) binary += String.fromCharCode(byte);
	return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

function randomToken(prefix: string): string {
	return prefix + base64url(crypto.getRandomValues(new Uint8Array(24)));
}

async function s256(verifier: string): Promise<string> {
	return base64url(new Uint8Array(await crypto.subtle.digest('SHA-256', encoder.encode(verifier))));
}

function json(body: unknown, status = 200): Response {
	return new Response(JSON.stringify(body), {
		status,
		headers: { 'content-type': 'application/json', 'cache-control': 'no-store' }
	});
}

function oauthError(error: string, status = 400): Response {
	return json({ error }, status);
}

function redirect(location: URL): Response {
	return new Response(null, { status: 302, headers: { location: location.href } });
}

export class FakePyloros {
	readonly issuer: string;
	/** Every token handed out, so tests can look for them in browser storage. */
	readonly issuedTokens: string[] = [];
	readonly revokedTokens = new Set<string>();
	/** When set, the next authorization request is answered with this OAuth error. */
	denyNextAuthorization: string | null = null;
	/** When true, every request fails like a network outage (no response). */
	offline = false;
	/** When set, token requests wait for it: a page can be left while its code exchange runs. */
	holdTokenRequests: Promise<void> | null = null;
	/** Token requests received, answered or not. */
	tokenRequests = 0;

	readonly #options: FakePylorosOptions;
	readonly #codes = new Map<string, PendingCode>();
	/** Refresh token -> scope; a token leaves the map when it is used (rotation) or revoked. */
	readonly #refreshTokens = new Map<string, string>();
	readonly #keys: Promise<CryptoKeyPair>;
	readonly #routes: Record<string, Handler>;

	constructor(options: FakePylorosOptions) {
		this.#options = options;
		this.issuer = options.issuer;
		this.#keys = crypto.subtle.generateKey(
			{ name: 'RSASSA-PKCS1-v1_5', modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: 'SHA-256' },
			false,
			['sign', 'verify']
		);
		this.#routes = {
			'GET /.well-known/openid-configuration': async () => json(this.#discovery()),
			'GET /authorize': async (_request, url) => this.#authorize(url),
			'POST /token': async (request) => {
				const form = new URLSearchParams(await request.text());
				this.tokenRequests += 1;
				await this.holdTokenRequests;
				return this.#token(form);
			},
			'POST /revoke': async (request) => this.#revoke(new URLSearchParams(await request.text())),
			'GET /logout': async (_request, url) => this.#logout(url)
		};
	}

	/** A fetch implementation backed by this fake. */
	readonly fetch = (input: RequestInfo | URL, init?: RequestInit): Promise<Response> =>
		this.handle(new Request(input, init));

	async handle(request: Request): Promise<Response> {
		const url = new URL(request.url);
		if (this.offline) throw new TypeError('fetch failed');
		const handler = this.#routes[`${request.method} ${url.pathname}`];
		return handler ? handler(request, url) : new Response('not found', { status: 404 });
	}

	/** Plays the browser's part of the authorization redirect: returns the callback URL. */
	async authorize(authorizationUrl: string): Promise<URL> {
		const response = await this.handle(new Request(authorizationUrl));
		const location = response.headers.get('location');
		if (response.status !== 302 || !location) throw new Error(`authorize failed: ${response.status}`);
		return new URL(location);
	}

	isActiveRefreshToken(token: string): boolean {
		return this.#refreshTokens.has(token);
	}

	/** Like an administrator ending every session: all refresh tokens stop working. */
	revokeAllRefreshTokens(): void {
		for (const token of this.#refreshTokens.keys()) this.revokedTokens.add(token);
		this.#refreshTokens.clear();
	}

	#discovery(): Record<string, unknown> {
		const base = this.issuer;
		return {
			issuer: base,
			authorization_endpoint: `${base}/authorize`,
			token_endpoint: `${base}/token`,
			revocation_endpoint: `${base}/revoke`,
			end_session_endpoint: `${base}/logout`,
			jwks_uri: `${base}/jwks`,
			response_types_supported: ['code'],
			code_challenge_methods_supported: ['S256'],
			id_token_signing_alg_values_supported: ['RS256'],
			token_endpoint_auth_methods_supported: ['none']
		};
	}

	#authorize(url: URL): Response {
		const params = url.searchParams;
		const redirectUri = params.get('redirect_uri') ?? '';
		const challenge = params.get('code_challenge');
		const validClient =
			params.get('client_id') === this.#options.clientId && this.#options.redirectUris.includes(redirectUri);
		if (!validClient || !challenge || params.get('code_challenge_method') !== 'S256') {
			return new Response('invalid authorization request', { status: 400 });
		}
		const target = new URL(redirectUri);
		const state = params.get('state');
		if (state) target.searchParams.set('state', state);
		if (this.denyNextAuthorization) {
			target.searchParams.set('error', this.denyNextAuthorization);
			this.denyNextAuthorization = null;
			return redirect(target);
		}
		const code = randomToken('code_');
		this.#codes.set(code, {
			redirectUri,
			challenge,
			nonce: params.get('nonce') ?? undefined,
			scope: params.get('scope') ?? ''
		});
		target.searchParams.set('code', code);
		return redirect(target);
	}

	async #token(form: URLSearchParams): Promise<Response> {
		if (form.get('client_id') !== this.#options.clientId) return oauthError('invalid_client', 401);
		switch (form.get('grant_type')) {
			case 'authorization_code':
				return this.#exchangeCode(form);
			case 'refresh_token':
				return this.#refresh(form);
			default:
				return oauthError('unsupported_grant_type');
		}
	}

	async #exchangeCode(form: URLSearchParams): Promise<Response> {
		const code = form.get('code') ?? '';
		const pending = this.#codes.get(code);
		this.#codes.delete(code); // single use
		if (!pending || pending.redirectUri !== form.get('redirect_uri')) return oauthError('invalid_grant');
		if ((await s256(form.get('code_verifier') ?? '')) !== pending.challenge) return oauthError('invalid_grant');
		return json(await this.#issue(pending.scope, pending.nonce));
	}

	async #refresh(form: URLSearchParams): Promise<Response> {
		const token = form.get('refresh_token') ?? '';
		const scope = this.#refreshTokens.get(token);
		if (scope === undefined) return oauthError('invalid_grant');
		this.#refreshTokens.delete(token); // rotation: each refresh token works once
		return json(await this.#issue(scope, undefined));
	}

	async #revoke(form: URLSearchParams): Promise<Response> {
		const token = form.get('token') ?? '';
		this.revokedTokens.add(token);
		this.#refreshTokens.delete(token);
		return new Response(null, { status: 200 });
	}

	#logout(url: URL): Response {
		const target = url.searchParams.get('post_logout_redirect_uri');
		const known = target !== null && this.#options.redirectUris.some((uri) => new URL(uri).origin === new URL(target).origin);
		return known ? redirect(new URL(target)) : new Response('signed out', { status: 200 });
	}

	async #issue(scope: string, nonce: string | undefined): Promise<TokenSet> {
		const tokens: TokenSet = {
			access_token: randomToken('at_'),
			refresh_token: randomToken('rt_'),
			id_token: await this.#idToken(nonce),
			token_type: 'Bearer',
			expires_in: this.#options.accessTokenTtlSeconds ?? 300,
			scope
		};
		this.#refreshTokens.set(tokens.refresh_token, scope);
		this.issuedTokens.push(tokens.access_token, tokens.refresh_token, tokens.id_token);
		return tokens;
	}

	async #idToken(nonce: string | undefined): Promise<string> {
		const now = Math.floor(Date.now() / 1000);
		const { user, clientId } = this.#options;
		const claims = { iss: this.issuer, aud: clientId, iat: now, exp: now + 300, nonce, ...user };
		const header = base64url(encoder.encode(JSON.stringify({ alg: 'RS256', typ: 'JWT', kid: 'fake' })));
		const payload = base64url(encoder.encode(JSON.stringify(claims)));
		const input = encoder.encode(`${header}.${payload}`);
		const { privateKey } = await this.#keys;
		const signature = await crypto.subtle.sign('RSASSA-PKCS1-v1_5', privateKey, input);
		return `${header}.${payload}.${base64url(new Uint8Array(signature))}`;
	}
}
