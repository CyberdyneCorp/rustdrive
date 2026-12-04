/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import DriveOperationFailures from './DriveOperationFailures.svelte';

const conflict = { title: 'An item with this name already exists.', status: 409, code: 'name_conflict', retryable: false, signInRequired: false };

describe('DriveOperationFailures', () => {
	it('shows each name conflict with the item name and says it was left unchanged', async () => {
		const onDismiss = vi.fn();
		render(DriveOperationFailures, {
			failures: [
				{ name: 'report.pdf', error: conflict },
				{ name: 'gone.txt', error: { title: 'Not found.', status: 404, code: 'not_found', retryable: false, signInRequired: false } }
			],
			onDismiss
		});

		const items = screen.getAllByRole('listitem');
		expect(items[0]?.textContent).toMatch(/report\.pdf:\s+an item with this name already exists here\. It was left unchanged\./);
		expect(items[1]?.textContent).toMatch(/gone\.txt:\s+Not found\./);
		expect(screen.getByRole('alert')).toBeInTheDocument();

		await userEvent.click(screen.getByRole('button', { name: 'Dismiss' }));
		expect(onDismiss).toHaveBeenCalledOnce();
	});

	it('renders names with markup as text', () => {
		const name = '<img src=x onerror="window.__pwned=1">.txt';
		const { container } = render(DriveOperationFailures, { failures: [{ name, error: conflict }], onDismiss: vi.fn() });
		expect(container.querySelector('img')).toBeNull();
		expect(screen.getByText(name)).toBeInTheDocument();
	});

	it('renders nothing without failures', () => {
		const { container } = render(DriveOperationFailures, { failures: [], onDismiss: vi.fn() });
		expect(container.querySelector('[role="alert"]')).toBeNull();
	});
});
