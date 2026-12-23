/** @vitest-environment jsdom */
import { fireEvent, render, screen } from '@testing-library/svelte';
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

	it('shows the picture, and the initials when it does not load', async () => {
		const picture = 'https://lh3.googleusercontent.com/a/x=s96-c';
		const { container } = render(SessionBar, {
			user: { subject: 's', displayName: 'Ada Lovelace', picture },
			onSignOut: vi.fn()
		});

		const image = container.querySelector('img')!;
		expect(image.getAttribute('src')).toBe(picture);
		expect(image.getAttribute('referrerpolicy')).toBe('no-referrer');
		expect(screen.queryByText('AL')).toBeNull();

		await fireEvent.error(image);
		expect(container.querySelector('img')).toBeNull();
		expect(screen.getByText('AL')).toBeTruthy();
	});
});
