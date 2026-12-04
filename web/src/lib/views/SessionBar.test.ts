/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import SessionBar from './SessionBar.svelte';

describe('SessionBar', () => {
	it('renders a user-controlled name with markup as plain text', () => {
		const name = '<img src=x onerror="window.__pwned=1"><script>window.__pwned=1</script>report.pdf';
		const { container } = render(SessionBar, {
			user: { subject: 's', displayName: name },
			onSignOut: vi.fn()
		});

		expect(screen.getByTestId('user-name').textContent).toBe(name);
		expect(container.querySelector('img')).toBeNull();
		expect(container.querySelector('script')).toBeNull();
	});
});
