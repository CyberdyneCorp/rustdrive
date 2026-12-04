import { describe, expect, it } from 'vitest';
import { SessionExpiredError } from '$lib/models/auth/AuthService';
import { apiErrorFromResponse } from '$lib/models/problem';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { ErrorPresenterVM, MAX_TIMER_DELAY_MS } from './ErrorPresenterVM.svelte';
import { NETWORK_ERROR_TITLE, SESSION_EXPIRED_TITLE, UNEXPECTED_ERROR_TITLE } from './presentError';

function problem(status: number, body: Record<string, unknown>, headers: Record<string, string> = {}) {
	return apiErrorFromResponse(
		new Response(JSON.stringify({ status, ...body }), {
			status,
			headers: { 'content-type': 'application/problem+json', ...headers }
		})
	);
}

/** A minimal screen: it keeps its items unless a load succeeds. */
class FakeScreen {
	items: string[] = ['a', 'b'];
	readonly errors: ErrorPresenterVM;
	readonly #load: () => Promise<string[]>;

	constructor(load: () => Promise<string[]>, timers: FakeTimers) {
		this.#load = load;
		this.errors = new ErrorPresenterVM(timers);
	}

	reload(): Promise<void> {
		return this.errors.run(async () => {
			this.items = await this.#load();
		});
	}
}

describe('ErrorPresenterVM with a 503', () => {
	it('shows the title, keeps the previous state and waits for Retry-After before a retry', async () => {
		const timers = new FakeTimers();
		const unavailable = await problem(
			503,
			{ title: 'Pyloros is not ready', code: 'role_claims_missing', detail: 'jwks fetch failed: 10.0.0.3' },
			{ 'retry-after': '5' }
		);
		let fail = true;
		const screen = new FakeScreen(async () => {
			if (fail) throw unavailable;
			return ['c'];
		}, timers);

		await screen.reload();

		expect(screen.items).toEqual(['a', 'b']);
		expect(screen.errors.error).toEqual({
			title: 'Pyloros is not ready',
			status: 503,
			code: 'role_claims_missing',
			retryable: true,
			retryAfterSeconds: 5,
			signInRequired: false
		});
		expect(JSON.stringify(screen.errors.error)).not.toContain('10.0.0.3');
		expect(screen.errors.canRetry).toBe(false);
		expect([...timers.pending.values()][0]?.ms).toBe(5000);

		await screen.errors.retry(); // too early: ignored
		expect(screen.errors.error?.status).toBe(503);

		timers.flush();
		expect(screen.errors.canRetry).toBe(true);

		fail = false;
		await screen.errors.retry();
		expect(screen.errors.error).toBeNull();
		expect(screen.items).toEqual(['c']);
	});

	it('offers an immediate retry without Retry-After', async () => {
		const timers = new FakeTimers();
		const error = await problem(503, { title: 'Service unavailable' });
		const vm = new ErrorPresenterVM(timers);

		await vm.run(() => Promise.reject(error));

		expect(vm.canRetry).toBe(true);
		expect(timers.pending.size).toBe(0);
	});

	it('cancels a pending Retry-After timer when the error is dismissed', async () => {
		const timers = new FakeTimers();
		const vm = new ErrorPresenterVM(timers);
		const error = await problem(503, { title: 'Busy' }, { 'retry-after': '30' });

		await vm.run(() => Promise.reject(error));
		vm.dismiss();

		expect(vm.error).toBeNull();
		expect(timers.pending.size).toBe(0);
	});
});

describe('ErrorPresenterVM with 4xx', () => {
	it.each([
		[400, 'Invalid page token', 'invalid_request'],
		[403, 'You need the drive.admin.audit permission', 'forbidden'],
		[404, 'Not found', 'not_found'],
		[409, 'An item with this name already exists', 'name_conflict'],
		[413, 'Payload too large', 'payload_too_large']
	])('%i shows the problem title and offers no retry', async (status, title, code) => {
		const vm = new ErrorPresenterVM(new FakeTimers());
		const error = await problem(status, { title, code, detail: 'node 7f3a in tenant b' });
		let calls = 0;

		await vm.run(async () => {
			calls += 1;
			throw error;
		});
		await vm.retry();

		expect(vm.error).toMatchObject({ title, status, code, retryable: false });
		expect(vm.canRetry).toBe(false);
		expect(calls).toBe(1);
		expect(JSON.stringify(vm.error)).not.toContain('tenant b');
	});

	it.each([408, 429])('%i is transient and offers a retry', async (status) => {
		const vm = new ErrorPresenterVM(new FakeTimers());
		await vm.run(async () => Promise.reject(await problem(status, { title: 'Slow down' })));
		expect(vm.error?.retryable).toBe(true);
	});
});

describe('ErrorPresenterVM with a very long Retry-After', () => {
	it('clamps the timer delay so it does not overflow and fire at once', async () => {
		const timers = new FakeTimers();
		const vm = new ErrorPresenterVM(timers);
		const error = await problem(503, { title: 'Down for maintenance' }, { 'retry-after': '3000000' });

		await vm.run(() => Promise.reject(error));

		expect([...timers.pending.values()][0]?.ms).toBe(MAX_TIMER_DELAY_MS);
		expect(vm.canRetry).toBe(false);
	});
});

describe('ErrorPresenterVM with other failures', () => {
	it('presents a network failure as retryable', async () => {
		const vm = new ErrorPresenterVM(new FakeTimers());
		await vm.run(() => Promise.reject(new TypeError('Failed to fetch')));
		expect(vm.error).toMatchObject({ title: NETWORK_ERROR_TITLE, retryable: true });
	});

	it('asks for a new sign-in when the API still answers 401 after the token refresh', async () => {
		const vm = new ErrorPresenterVM(new FakeTimers());
		await vm.run(async () => Promise.reject(await problem(401, { title: 'You are not signed in.' })));
		expect(vm.error).toMatchObject({ status: 401, retryable: false, signInRequired: true });
	});

	it('asks for a new sign-in when the session expired', async () => {
		const vm = new ErrorPresenterVM(new FakeTimers());
		await vm.run(() => Promise.reject(new SessionExpiredError()));
		expect(vm.error).toMatchObject({ title: SESSION_EXPIRED_TITLE, retryable: false, signInRequired: true });
	});

	it('hides the message of an unexpected error', async () => {
		const vm = new ErrorPresenterVM(new FakeTimers());
		await vm.run(() => Promise.reject(new Error('undefined is not a function at x.js:1')));
		expect(vm.error).toMatchObject({ title: UNEXPECTED_ERROR_TITLE, retryable: false });
	});

	it('is busy while the action runs and returns its value', async () => {
		const vm = new ErrorPresenterVM(new FakeTimers());
		let release: (value: number) => void = () => {};
		const running = vm.run(() => new Promise<number>((resolve) => (release = resolve)));

		expect(vm.busy).toBe(true);
		release(42);
		expect(await running).toBe(42);
		expect(vm.busy).toBe(false);
	});
});
