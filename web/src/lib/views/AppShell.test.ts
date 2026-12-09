/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import { createRawSnippet } from 'svelte';
import { describe, expect, it } from 'vitest';
import { createAuthHarness } from '$lib/testing/authHarness';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { ShellVM } from '$lib/viewmodels/ShellVM.svelte';
import AppShell from './AppShell.svelte';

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
});
