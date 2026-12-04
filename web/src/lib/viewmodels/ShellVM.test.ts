import { describe, expect, it } from 'vitest';
import { createAuthHarness, TEST_ISSUER } from '$lib/testing/authHarness';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { NETWORK_ERROR_TITLE, SESSION_EXPIRED_TITLE } from './presentError';
import { ShellVM } from './ShellVM.svelte';

const at = (path: string) => new URL(path, 'https://drive.example.com');

function setup() {
	const h = createAuthHarness();
	const shell = new ShellVM(async () => h.auth, new FakeTimers());
	return { h, shell };
}

describe('ShellVM auth guard', () => {
	it('sends a visitor without a session to Pyloros and back to the requested route', async () => {
		const { h, shell } = setup();

		await shell.open(at('/drives/d1?view=grid'));

		expect(shell.ready).toBe(false);
		expect(h.lastNavigation()).toContain(`${TEST_ISSUER}/authorize`);
		const returnTo = await h.auth.completeSignIn(await h.pyloros.authorize(h.lastNavigation()));
		expect(returnTo).toBe('/drives/d1?view=grid');

		await shell.open(at(returnTo));
		expect(shell.ready).toBe(true);
		expect(shell.user?.displayName).toBe('Ada Lovelace');
	});

	it('renders public routes without a session', async () => {
		const { h, shell } = setup();
		await shell.open(at('/auth/callback?code=c&state=s'));
		expect(shell.ready).toBe(true);
		expect(h.navigations).toHaveLength(0);
	});

	it('shows a retryable error when the services cannot load, then recovers', async () => {
		const h = createAuthHarness();
		let attempts = 0;
		const shell = new ShellVM(async () => {
			attempts += 1;
			if (attempts === 1) throw new TypeError('Failed to fetch');
			return h.auth;
		}, new FakeTimers());

		await shell.open(at('/auth/callback'));
		expect(shell.errors.error).toMatchObject({ title: NETWORK_ERROR_TITLE, retryable: true });
		expect(shell.ready).toBe(false);

		await shell.retry();
		expect(shell.errors.error).toBeNull();
		expect(shell.ready).toBe(true);
	});

	it('shows a retryable error when Pyloros is unreachable at sign-in', async () => {
		const { h, shell } = setup();
		h.pyloros.offline = true;

		await shell.open(at('/'));
		expect(shell.errors.error?.retryable).toBe(true);

		h.pyloros.offline = false;
		await shell.retry();
		expect(shell.errors.error).toBeNull();
		expect(h.lastNavigation()).toContain('/authorize');
	});
});

describe('ShellVM session', () => {
	it('returns to sign-in when the refresh token was revoked', async () => {
		const { h, shell } = setup();
		await h.signIn();
		await shell.open(at('/files'));
		h.pyloros.revokeAllRefreshTokens();
		h.advance(600_000);

		await shell.errors.run(() => h.auth.accessToken());
		expect(shell.errors.error).toMatchObject({ title: SESSION_EXPIRED_TITLE, signInRequired: true });

		await shell.signInAgain();
		const authorize = new URL(h.lastNavigation());
		expect(authorize.pathname).toBe('/authorize');
		expect(await h.auth.completeSignIn(await h.pyloros.authorize(authorize.href))).toBe('/files');
	});

	it('signs out through Pyloros and hides the app', async () => {
		const { h, shell } = setup();
		await h.signIn();
		await shell.open(at('/'));

		await shell.signOut();

		expect(shell.user).toBeNull();
		expect(shell.ready).toBe(false);
		expect(h.auth.isSignedIn()).toBe(false);
		expect(h.lastNavigation()).toContain(`${TEST_ISSUER}/logout`);
	});
});
