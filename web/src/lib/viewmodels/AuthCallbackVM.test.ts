import { describe, expect, it } from 'vitest';
import { createAuthHarness } from '$lib/testing/authHarness';
import { AuthCallbackVM, SIGN_IN_MESSAGES } from './AuthCallbackVM.svelte';

function setup() {
	const h = createAuthHarness();
	const visited: string[] = [];
	const vm = new AuthCallbackVM(h.auth, (path) => {
		visited.push(path);
	});
	return { h, vm, visited };
}

describe('AuthCallbackVM', () => {
	it('finishes sign-in and goes back to the requested route', async () => {
		const { h, vm, visited } = setup();
		const callback = await h.startSignIn('/drives/d1');

		await vm.complete(callback);

		expect(vm.failure).toBeNull();
		expect(visited).toEqual(['/drives/d1']);
		expect(h.auth.isSignedIn()).toBe(true);
	});

	it('explains a cancelled sign-in and keeps no token', async () => {
		const { h, vm, visited } = setup();
		h.pyloros.denyNextAuthorization = 'access_denied';

		await vm.complete(await h.startSignIn());

		expect(vm.failure).toBe(SIGN_IN_MESSAGES.cancelled);
		expect(visited).toEqual([]);
		expect(h.auth.isSignedIn()).toBe(false);
		expect(h.storage.length).toBe(0);
	});

	it('rejects a callback with a mismatched state', async () => {
		const { h, vm } = setup();
		const callback = await h.startSignIn();
		callback.searchParams.set('state', 'attacker');

		await vm.complete(callback);

		expect(vm.failure).toBe(SIGN_IN_MESSAGES.state_mismatch);
		expect(h.auth.isSignedIn()).toBe(false);
	});

	it('signs in again quietly when the callback page was reloaded mid-exchange', async () => {
		const { h } = setup();
		h.pyloros.holdTokenRequests = new Promise(() => {});
		const callback = await h.startSignIn('/drives/d1');
		void h.auth.completeSignIn(callback);
		await expect.poll(() => h.pyloros.tokenRequests).toBe(1);
		const visited: string[] = [];
		const reloaded = new AuthCallbackVM(h.loadPage(), (path) => {
			visited.push(path);
		});

		await reloaded.complete(callback);

		expect(reloaded.failure).toBeNull();
		expect(visited).toEqual([]);
		expect(h.lastNavigation()).toContain('/authorize');
	});

	it('reports any other Pyloros error as a failed sign-in', async () => {
		const { h, vm } = setup();
		h.pyloros.denyNextAuthorization = 'server_error';

		await vm.complete(await h.startSignIn());

		expect(vm.failure).toBe(SIGN_IN_MESSAGES.failed);
	});

	it('starts a new sign-in on request', async () => {
		const { h, vm } = setup();
		await vm.signInAgain();
		expect(new URL(h.lastNavigation()).pathname).toBe('/authorize');
	});
});
