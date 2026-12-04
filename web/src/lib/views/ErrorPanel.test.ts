/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { apiErrorFromResponse } from '$lib/models/problem';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { ErrorPresenterVM } from '$lib/viewmodels/ErrorPresenterVM.svelte';
import ErrorPanel from './ErrorPanel.svelte';

async function presenterWith(status: number, headers: Record<string, string> = {}) {
	const timers = new FakeTimers();
	const presenter = new ErrorPresenterVM(timers);
	const error = await apiErrorFromResponse(
		new Response(JSON.stringify({ title: `Problem ${status}`, status, detail: 'secret detail' }), {
			status,
			headers: { 'content-type': 'application/problem+json', ...headers }
		})
	);
	await presenter.run(() => Promise.reject(error));
	return { presenter, timers };
}

describe('ErrorPanel', () => {
	it('renders nothing without an error', () => {
		render(ErrorPanel, { presenter: new ErrorPresenterVM(new FakeTimers()) });
		expect(screen.queryByRole('alert')).toBeNull();
	});

	it('shows the title of a 503 with a retry action, but not the detail', async () => {
		const { presenter } = await presenterWith(503);
		const onRetry = vi.fn();
		render(ErrorPanel, { presenter, onRetry });

		expect(screen.getByRole('alert')).toHaveTextContent('Problem 503');
		expect(screen.queryByText(/secret detail/)).toBeNull();
		await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
		expect(onRetry).toHaveBeenCalledOnce();
	});

	it('disables retry until Retry-After has passed', async () => {
		const { presenter } = await presenterWith(503, { 'retry-after': '10' });
		render(ErrorPanel, { presenter });

		expect(screen.getByRole('button', { name: 'Retry' })).toBeDisabled();
		expect(screen.getByText('You can retry in 10 seconds.')).toBeInTheDocument();
	});

	it('offers no retry for a 404', async () => {
		const { presenter } = await presenterWith(404);
		render(ErrorPanel, { presenter });

		expect(screen.getByRole('alert')).toHaveTextContent('Problem 404');
		expect(screen.queryByRole('button')).toBeNull();
	});
});
