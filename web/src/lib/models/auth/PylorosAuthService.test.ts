import { describe, expect, it } from 'vitest';
import {
	createAuthHarness,
	TEST_CLIENT_ID,
	TEST_ISSUER,
	TEST_REDIRECT_URI,
	TEST_SIGNED_OUT_URI
} from '$lib/testing/authHarness';
import { SessionExpiredError, SignInError } from './AuthService';

async function signInError(promise: Promise<unknown>): Promise<SignInError> {
	const error = await promise.then(
		() => null,
		(e: unknown) => e
	);
	expect(error).toBeInstanceOf(SignInError);
	return error as SignInError;
}

describe('PylorosAuthService sign-in', () => {
	it('redirects to Pyloros with an S256 PKCE challenge, state and nonce', async () => {
		const h = createAuthHarness();
		await h.auth.signIn('/files');

		const url = new URL(h.lastNavigation());
		expect(url.origin + url.pathname).toBe(`${TEST_ISSUER}/authorize`);
		expect(url.searchParams.get('client_id')).toBe(TEST_CLIENT_ID);
		expect(url.searchParams.get('redirect_uri')).toBe(TEST_REDIRECT_URI);
		expect(url.searchParams.get('response_type')).toBe('code');
		expect(url.searchParams.get('code_challenge_method')).toBe('S256');
		expect(url.searchParams.get('code_challenge')).toMatch(/^[\w-]{43}$/);
		expect(url.searchParams.get('state')).toBeTruthy();
		expect(url.searchParams.get('nonce')).toBeTruthy();
		expect(url.searchParams.get('scope')?.split(' ')).toEqual(
			expect.arrayContaining([
				'openid',
				'roles',
				'offline_access',
				'rustdrive:read',
				'rustdrive:write',
				'rustdrive:share'
			])
		);
		expect(url.searchParams.get('scope')?.split(' ')).not.toContain('rustdrive:admin');
		expect(h.auth.isSignedIn()).toBe(false);
	});

	it('completes the flow and returns to the requested route', async () => {
		const h = createAuthHarness();
		const returnTo = await h.signIn('/files?sort=name');

		expect(returnTo).toBe('/files?sort=name');
		expect(h.auth.isSignedIn()).toBe(true);
		expect(h.auth.user).toEqual({ subject: 'user-1', displayName: 'Ada Lovelace', email: 'ada@example.com' });
		const token = await h.auth.accessToken();
		expect(h.pyloros.issuedTokens).toContain(token);
	});

	it('takes the picture from the ID token, only from the host the page may load', async () => {
		const user = { sub: 'user-1', name: 'Ada Lovelace', email: 'ada@example.com' };
		const google = createAuthHarness({ user: { ...user, picture: 'https://lh3.googleusercontent.com/a/x=s96-c' } });
		await google.signIn('/');
		expect(google.auth.user?.picture).toBe('https://lh3.googleusercontent.com/a/x=s96-c');

		const other = createAuthHarness({ user: { ...user, picture: 'https://tracker.example/x.png' } });
		await other.signIn('/');
		expect(other.auth.user?.picture).toBeUndefined();
	});

	it('never writes a token to web storage and clears the pending sign-in', async () => {
		const h = createAuthHarness();
		await h.signIn();
		await h.auth.accessToken();

		expect(h.storage.length).toBe(0);
		for (const written of h.storage.writes) {
			for (const token of h.pyloros.issuedTokens) expect(written).not.toContain(token);
		}
	});

	it('only returns to paths on this origin', async () => {
		const h = createAuthHarness();
		expect(await h.signIn('//evil.example.com/x')).toBe('/');
		expect(await h.signIn('https://evil.example.com/')).toBe('/');
	});

	it('reports a cancelled sign-in and stores no token', async () => {
		const h = createAuthHarness();
		h.pyloros.denyNextAuthorization = 'access_denied';
		const callback = await h.startSignIn();

		const error = await signInError(h.auth.completeSignIn(callback));
		expect(error.reason).toBe('cancelled');
		expect(h.auth.isSignedIn()).toBe(false);
		await expect(h.auth.accessToken()).rejects.toBeInstanceOf(SessionExpiredError);
		expect(h.storage.length).toBe(0);
	});

	it('rejects a callback whose state does not match', async () => {
		const h = createAuthHarness();
		const callback = await h.startSignIn();
		callback.searchParams.set('state', 'forged');

		expect((await signInError(h.auth.completeSignIn(callback))).reason).toBe('state_mismatch');
		expect(h.auth.isSignedIn()).toBe(false);
	});

	it('rejects a callback with no pending sign-in (replayed or from another tab)', async () => {
		const h = createAuthHarness();
		const callback = await h.startSignIn();
		await h.auth.completeSignIn(callback);
		const replay = createAuthHarness();

		expect((await signInError(replay.auth.completeSignIn(callback))).reason).toBe('state_mismatch');
	});

	it('starts a new sign-in when the callback is reloaded while its code exchange runs', async () => {
		const h = createAuthHarness();
		let abort = (_: Error) => {};
		// Leaving the page aborts its token request, and the old page still sees that failure.
		h.pyloros.holdTokenRequests = new Promise((_, reject) => (abort = reject));
		const callback = await h.startSignIn('/drives/d1?view=grid', { admin: true });
		const firstState = new URL(h.lastNavigation()).searchParams.get('state');
		const first = h.auth.completeSignIn(callback);
		await expect.poll(() => h.pyloros.tokenRequests).toBe(1);
		h.pyloros.holdTokenRequests = null;
		abort(new TypeError('Failed to fetch'));
		expect((await signInError(first)).reason).toBe('failed');

		const reloaded = h.loadPage();
		expect(await reloaded.completeSignIn(callback)).toBeNull();

		expect(h.pyloros.tokenRequests).toBe(1); // the spent code is never sent again
		const restart = new URL(h.lastNavigation());
		expect(restart.origin + restart.pathname).toBe(`${TEST_ISSUER}/authorize`);
		expect(restart.searchParams.get('state')).not.toBe(firstState);
		expect(restart.searchParams.get('scope')?.split(' ')).toContain('rustdrive:admin');
		expect(await reloaded.completeSignIn(await h.pyloros.authorize(restart.href))).toBe('/drives/d1?view=grid');
		expect(reloaded.isSignedIn()).toBe(true);
	});

	it('refuses a reloaded callback once its sign-in finished, and a forged state on a reload', async () => {
		const h = createAuthHarness();
		const callback = await h.startSignIn('/files');
		await h.auth.completeSignIn(callback);
		expect(h.storage.length).toBe(0);
		expect((await signInError(h.loadPage().completeSignIn(callback))).reason).toBe('state_mismatch');

		h.pyloros.holdTokenRequests = new Promise(() => {});
		const second = await h.startSignIn('/files');
		void h.auth.completeSignIn(second);
		await expect.poll(() => h.pyloros.tokenRequests).toBe(2);
		const forged = new URL(second);
		forged.searchParams.set('state', 'forged');
		const navigations = h.navigations.length;

		expect((await signInError(h.loadPage().completeSignIn(forged))).reason).toBe('state_mismatch');
		expect(h.navigations.length).toBe(navigations);
		expect(h.storage.length).toBe(0);
	});

	it('fails when Pyloros rejects the code exchange', async () => {
		const h = createAuthHarness();
		const callback = await h.startSignIn();
		callback.searchParams.set('code', 'code_unknown');

		expect((await signInError(h.auth.completeSignIn(callback))).reason).toBe('failed');
		expect(h.auth.isSignedIn()).toBe(false);
	});

	it('allows a plain-http issuer only on loopback', async () => {
		const loopback = createAuthHarness({ issuer: 'http://127.0.0.1:28000' });
		await loopback.signIn();
		expect(loopback.auth.isSignedIn()).toBe(true);

		const remote = createAuthHarness({ issuer: 'http://pyloros.example.com' });
		await expect(remote.auth.signIn('/')).rejects.toThrow();
	});
});

describe('PylorosAuthService admin scope', () => {
	const requestedScopes = (h: ReturnType<typeof createAuthHarness>) =>
		new URL(h.lastNavigation()).searchParams.get('scope')?.split(' ') ?? [];

	it('asks for rustdrive:admin only when an admin screen needs it', async () => {
		const h = createAuthHarness();
		await h.signIn('/drives');
		expect(h.auth.hasAdminScope()).toBe(false);

		await h.auth.signIn('/admin/hooks', { admin: true });
		expect(requestedScopes(h)).toEqual(expect.arrayContaining(['rustdrive:read', 'rustdrive:admin']));
		await h.auth.completeSignIn(await h.pyloros.authorize(h.lastNavigation()));
		expect(h.auth.hasAdminScope()).toBe(true);
	});

	it('keeps the admin scope across a refresh, and drops it on the next plain sign-in', async () => {
		const h = createAuthHarness();
		await h.signIn('/admin/hooks', { admin: true });
		h.advance(600_000);
		await h.auth.accessToken();
		expect(h.auth.hasAdminScope()).toBe(true);

		await h.signIn('/settings/webhooks');
		expect(requestedScopes(h)).not.toContain('rustdrive:admin');
		expect(h.auth.hasAdminScope()).toBe(false);
	});

	it('revokes the replaced session when switching scope', async () => {
		const h = createAuthHarness();
		await h.signIn('/drives');
		const refreshToken = h.pyloros.issuedTokens[1]!;

		await h.auth.signIn('/admin/hooks', { admin: true });

		expect(h.pyloros.revokedTokens.has(refreshToken)).toBe(true);
		expect(h.auth.isSignedIn()).toBe(false);
	});
});

describe('PylorosAuthService tokens', () => {
	it('reuses the access token while it is fresh', async () => {
		const h = createAuthHarness();
		await h.signIn();
		const first = await h.auth.accessToken();
		h.advance(60_000);
		expect(await h.auth.accessToken()).toBe(first);
	});

	it('refreshes before expiry and rotates the refresh token', async () => {
		const h = createAuthHarness({ accessTokenTtlSeconds: 300 });
		await h.signIn();
		const first = await h.auth.accessToken();
		const firstRefresh = h.pyloros.issuedTokens[1]!;

		h.advance(280_000);
		const second = await h.auth.accessToken();

		expect(second).not.toBe(first);
		expect(h.pyloros.isActiveRefreshToken(firstRefresh)).toBe(false);
		expect(h.pyloros.isActiveRefreshToken(h.pyloros.issuedTokens.at(-2)!)).toBe(true);
	});

	it('runs a single refresh for concurrent callers', async () => {
		const h = createAuthHarness();
		await h.signIn();
		const issuedBefore = h.pyloros.issuedTokens.length;
		h.advance(600_000);

		const tokens = await Promise.all([h.auth.accessToken(), h.auth.accessToken(), h.auth.accessToken()]);

		expect(new Set(tokens).size).toBe(1);
		expect(h.pyloros.issuedTokens.length - issuedBefore).toBe(3); // one access, refresh and ID token
	});

	it('refreshes on demand after the API rejected the token', async () => {
		const h = createAuthHarness();
		await h.signIn();
		const first = await h.auth.accessToken();
		expect(await h.auth.accessToken({ forceRefresh: true })).not.toBe(first);
	});

	it('ends the session when the refresh token was revoked', async () => {
		const h = createAuthHarness();
		await h.signIn();
		h.pyloros.revokeAllRefreshTokens();
		h.advance(600_000);

		await expect(h.auth.accessToken()).rejects.toBeInstanceOf(SessionExpiredError);
		expect(h.auth.isSignedIn()).toBe(false);
		expect(h.auth.user).toBeNull();
	});

	it('keeps the session when Pyloros is unreachable', async () => {
		const h = createAuthHarness();
		await h.signIn();
		h.pyloros.offline = true;
		h.advance(600_000);

		await expect(h.auth.accessToken()).rejects.toBeInstanceOf(TypeError);
		expect(h.auth.isSignedIn()).toBe(true);

		h.pyloros.offline = false;
		await expect(h.auth.accessToken()).resolves.toMatch(/^at_/);
	});
});

describe('PylorosAuthService sign-out', () => {
	it('revokes the refresh token, forgets the session and ends the Pyloros session', async () => {
		const h = createAuthHarness();
		await h.signIn();
		const refreshToken = h.pyloros.issuedTokens[1]!;
		const idToken = h.pyloros.issuedTokens[2]!;

		await h.auth.signOut();

		expect(h.pyloros.revokedTokens.has(refreshToken)).toBe(true);
		expect(h.auth.isSignedIn()).toBe(false);
		await expect(h.auth.accessToken()).rejects.toBeInstanceOf(SessionExpiredError);
		const logout = new URL(h.lastNavigation());
		expect(logout.origin + logout.pathname).toBe(`${TEST_ISSUER}/logout`);
		expect(logout.searchParams.get('client_id')).toBe(TEST_CLIENT_ID);
		expect(logout.searchParams.get('id_token_hint')).toBe(idToken);
		expect(logout.searchParams.get('post_logout_redirect_uri')).toBe(TEST_SIGNED_OUT_URI);
	});

	it('still signs out locally when Pyloros cannot be reached', async () => {
		const h = createAuthHarness();
		await h.signIn();
		h.pyloros.offline = true;

		await h.auth.signOut();

		expect(h.auth.isSignedIn()).toBe(false);
		expect(h.lastNavigation()).toContain('/logout');
	});
});
