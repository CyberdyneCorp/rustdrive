/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { createRawSnippet } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PublicScope } from '$lib/api/public';
import { PUBLIC_FAILURE_TITLES } from '$lib/api/publicErrors';
import { ApiError } from '$lib/models/problem';
import PublicTokenPage from './PublicTokenPage.svelte';

interface Loaded {
	title: string;
}

const titled = createRawSnippet((value: () => Loaded) => ({
	render: () => `<h1>${value().title}</h1>`
}));

function renderPage(scope: PublicScope, load: (token: string) => Promise<Loaded>) {
	return render(PublicTokenPage<Loaded>, { scope, token: 'tok', load, children: titled });
}

function apiError(status: number, retryAfterSeconds?: number) {
	return new ApiError({ title: `Server says ${status}`, status }, retryAfterSeconds);
}

function deferred<T>() {
	let resolve!: (value: T) => void;
	const promise = new Promise<T>((r) => (resolve = r));
	return { promise, resolve };
}

afterEach(() => {
	vi.useRealTimers();
});

describe('PublicTokenPage', () => {
	it('shows a loading state, then the loaded content', async () => {
		const pending = deferred<Loaded>();
		const load = vi.fn(() => pending.promise);
		renderPage('r', load);

		expect(screen.getByRole('status')).toHaveTextContent('Loading');
		expect(load).toHaveBeenCalledWith('tok');

		pending.resolve({ title: 'Receipts' });
		expect(await screen.findByRole('heading', { name: 'Receipts' })).toBeInTheDocument();
		expect(screen.queryByRole('status')).toBeNull();
	});

	it.each([
		['s', 404, 'not-found'],
		['s', 410, 'gone'],
		['r', 404, 'not-found'],
		['r', 410, 'gone']
	] as const)('%s: a %i shows its fixed message, no content and no retry', async (scope, status, kind) => {
		renderPage(scope, () => Promise.reject(apiError(status)));

		const alert = await screen.findByRole('alert');
		expect(alert).toHaveTextContent(PUBLIC_FAILURE_TITLES[scope][kind]);
		expect(alert).not.toHaveTextContent('Server says');
		expect(screen.queryByRole('button')).toBeNull();
		expect(screen.queryByRole('heading')).toBeNull();
	});

	it('offers a retry after a 429 once Retry-After has passed, and loads again', async () => {
		vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
		const load = vi
			.fn<(token: string) => Promise<Loaded>>()
			.mockRejectedValueOnce(apiError(429, 5))
			.mockResolvedValueOnce({ title: 'Receipts' });
		renderPage('r', load);

		const alert = await screen.findByRole('alert');
		expect(alert).toHaveTextContent(PUBLIC_FAILURE_TITLES.r['rate-limited']);
		expect(alert).toHaveTextContent('You can try again in 5 seconds.');
		const retry = screen.getByRole('button', { name: 'Try again' });
		expect(retry).toBeDisabled();

		await vi.advanceTimersByTimeAsync(5_000);
		expect(retry).toBeEnabled();
		vi.useRealTimers();
		await userEvent.click(retry);

		expect(await screen.findByRole('heading', { name: 'Receipts' })).toBeInTheDocument();
		expect(load).toHaveBeenCalledTimes(2);
	});
});
