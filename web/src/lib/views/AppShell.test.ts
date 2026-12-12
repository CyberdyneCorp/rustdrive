/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { createRawSnippet } from 'svelte';
import { describe, expect, it } from 'vitest';
import { createAuthHarness } from '$lib/testing/authHarness';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { ShellVM } from '$lib/viewmodels/ShellVM.svelte';
import AppShell from './AppShell.svelte';
import { initials, navSection } from './navigation';

const children = createRawSnippet(() => ({ render: () => '<p>page</p>' }));

function shell(signedIn: boolean, permissions: string[] = []): ShellVM {
	const h = createAuthHarness();
	const vm = new ShellVM(async () => h.auth, new FakeTimers());
	vm.user = signedIn ? { subject: 'ada', displayName: 'Ada Lovelace' } : null;
	vm.permissions = permissions;
	return vm;
}

describe('AppShell', () => {
	it('links a signed-in user to Settings → Access keys', () => {
		render(AppShell, { shell: shell(true), children });
		expect(screen.getByRole('link', { name: 'Settings' })).toHaveAttribute('href', '/settings/access-keys');
	});

	it('links Webhooks for every signed-in user, Hooks only with drive.admin.hooks', () => {
		render(AppShell, { shell: shell(true), children });
		expect(screen.getByRole('link', { name: 'Webhooks' })).toHaveAttribute('href', '/settings/webhooks');
		expect(screen.queryByRole('link', { name: 'Hooks' })).toBeNull();
	});

	it('links Hooks for drive.admin.hooks', () => {
		render(AppShell, { shell: shell(true, ['drive.webhooks.manage', 'drive.admin.hooks']), children });
		expect(screen.getByRole('link', { name: 'Webhooks' })).toHaveAttribute('href', '/settings/webhooks');
		expect(screen.getByRole('link', { name: 'Hooks' })).toHaveAttribute('href', '/admin/hooks');
	});

	it('links Sites only for drive.site.publish', () => {
		render(AppShell, { shell: shell(true), children });
		expect(screen.queryByRole('link', { name: 'Sites' })).toBeNull();
	});

	it('links Sites for drive.site.publish', () => {
		render(AppShell, { shell: shell(true, ['drive.site.publish']), children });
		expect(screen.getByRole('link', { name: 'Sites' })).toHaveAttribute('href', '/sites');
	});

	it('shows no navigation without a user', () => {
		render(AppShell, { shell: shell(false), children });
		expect(screen.queryByRole('link', { name: 'Settings' })).toBeNull();
	});

	it('links drives and Shared with me, and the trash of the open drive', () => {
		render(AppShell, { shell: shell(true), children, path: '/drives/d1/trash', driveId: 'd1' });
		expect(screen.getByRole('link', { name: 'My drives' })).toHaveAttribute('href', '/');
		expect(screen.getByRole('link', { name: 'Shared with me' })).toHaveAttribute('href', '/shared-with-me');
		expect(screen.getByRole('link', { name: 'Trash' })).toHaveAttribute('href', '/drives/d1/trash');
	});

	it('links no trash outside a drive', () => {
		render(AppShell, { shell: shell(true), children, path: '/shared-with-me' });
		expect(screen.queryByRole('link', { name: 'Trash' })).toBeNull();
	});

	it('marks the entry of the current page', () => {
		render(AppShell, { shell: shell(true), children, path: '/settings/webhooks' });
		expect(screen.getByRole('link', { name: 'Webhooks' })).toHaveAttribute('aria-current', 'page');
		expect(screen.getByRole('link', { name: 'My drives' })).not.toHaveAttribute('aria-current');
	});

	it('opens the collapsed navigation with its labelled button and closes it on a link', async () => {
		render(AppShell, { shell: shell(true), children, path: '/' });
		const toggle = screen.getByRole('button', { name: 'Open navigation' });
		expect(toggle).toHaveAttribute('aria-expanded', 'false');
		const sidebar = document.getElementById(toggle.getAttribute('aria-controls')!)!;
		expect(sidebar).toContainElement(screen.getByRole('link', { name: 'My drives' }));

		await userEvent.click(toggle);
		expect(toggle).toHaveAttribute('aria-expanded', 'true');
		expect(sidebar).toHaveClass('open');
		await userEvent.click(screen.getByRole('link', { name: 'Shared with me' }));
		expect(sidebar).not.toHaveClass('open');
	});
});

describe('navigation', () => {
	it('maps paths to sidebar sections', () => {
		expect(navSection('/')).toBe('drives');
		expect(navSection('/drives/d1/folders/f1')).toBe('drives');
		expect(navSection('/drives/d1/trash')).toBe('trash');
		expect(navSection('/shared-with-me')).toBe('shared');
		expect(navSection('/settings/access-keys')).toBe('settings');
		expect(navSection('/settings/webhooks')).toBe('webhooks');
		expect(navSection('/admin/hooks')).toBe('hooks');
		expect(navSection('/sites')).toBe('sites');
		expect(navSection('/auth/callback')).toBeNull();
	});

	it('takes initials from the first two words', () => {
		expect(initials('Ada Lovelace')).toBe('AL');
		expect(initials('  grace  brewster hopper ')).toBe('GB');
		expect(initials('')).toBe('');
	});
});
