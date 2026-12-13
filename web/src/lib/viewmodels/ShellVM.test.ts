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

		await shell.open(at(returnTo ?? '/'));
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

describe('ShellVM admin scope', () => {
	const scopes = (h: ReturnType<typeof createAuthHarness>) =>
		new URL(h.lastNavigation()).searchParams.get('scope')?.split(' ') ?? [];

	it('signs in again with rustdrive:admin on entering an admin route, and without it on leaving', async () => {
		const { h, shell } = setup();
		await h.signIn('/settings/webhooks');
		await shell.open(at('/settings/webhooks'));
		expect(shell.ready).toBe(true);
		expect(h.navigations).toHaveLength(1);

		await shell.open(at('/admin/hooks'));
		expect(shell.ready).toBe(false);
		expect(scopes(h)).toContain('rustdrive:admin');
		expect(await h.auth.completeSignIn(await h.pyloros.authorize(h.lastNavigation()))).toBe('/admin/hooks');
		await shell.open(at('/admin/hooks'));
		expect(shell.ready).toBe(true);

		await shell.open(at('/settings/webhooks'));
		expect(shell.ready).toBe(false);
		expect(scopes(h)).not.toContain('rustdrive:admin');
		await h.auth.completeSignIn(await h.pyloros.authorize(h.lastNavigation()));
		expect(h.auth.hasAdminScope()).toBe(false);
	});

	it('signs in again on an admin route with the admin scope after the session ended', async () => {
		const { h, shell } = setup();
		await h.signIn('/admin/hooks', { admin: true });
		await shell.open(at('/admin/hooks'));
		h.pyloros.revokeAllRefreshTokens();
		h.advance(600_000);
		await shell.errors.run(() => h.auth.accessToken());

		await shell.signInAgain();
		expect(scopes(h)).toContain('rustdrive:admin');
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

describe('ShellVM permissions', () => {
	async function signedIn(loadPermissions: () => Promise<readonly string[]>) {
		const h = createAuthHarness();
		const shell = new ShellVM(async () => h.auth, new FakeTimers(), loadPermissions);
		await shell.open(at('/'));
		await h.auth.completeSignIn(await h.pyloros.authorize(h.lastNavigation()));
		return shell;
	}

	it('loads the caller\'s permissions once a session exists, once per session', async () => {
		let loads = 0;
		const shell = await signedIn(async () => {
			loads += 1;
			return ['drive.webhooks.manage'];
		});
		expect(loads).toBe(0);

		await shell.open(at('/drives'));
		await shell.open(at('/settings/access-keys'));
		expect(loads).toBe(1);
		expect(shell.holds('drive.webhooks.manage')).toBe(true);
		expect(shell.holds('drive.admin.hooks')).toBe(false);
	});

	it('shows no extra links when the permissions cannot load, and tries again later', async () => {
		let loads = 0;
		const shell = await signedIn(async () => {
			loads += 1;
			if (loads === 1) throw new TypeError('Failed to fetch');
			return ['drive.admin.hooks'];
		});

		await shell.open(at('/drives'));
		expect(shell.permissions).toEqual([]);
		expect(shell.errors.error).toBeNull();
		await shell.open(at('/drives'));
		expect(shell.holds('drive.admin.hooks')).toBe(true);
	});
});
