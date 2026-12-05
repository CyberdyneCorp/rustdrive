/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import { createRawSnippet } from 'svelte';
import { describe, expect, it } from 'vitest';
import { createAuthHarness } from '$lib/testing/authHarness';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { ShellVM } from '$lib/viewmodels/ShellVM.svelte';
import AppShell from './AppShell.svelte';

const children = createRawSnippet(() => ({ render: () => '<p>page</p>' }));

function shell(signedIn: boolean): ShellVM {
	const h = createAuthHarness();
	const vm = new ShellVM(async () => h.auth, new FakeTimers());
	vm.user = signedIn ? { subject: 'ada', displayName: 'Ada Lovelace' } : null;
	return vm;
}

describe('AppShell', () => {
	it('links a signed-in user to Settings → Access keys', () => {
		render(AppShell, { shell: shell(true), children });
		expect(screen.getByRole('link', { name: 'Settings' })).toHaveAttribute('href', '/settings/access-keys');
	});

	it('shows no navigation without a user', () => {
		render(AppShell, { shell: shell(false), children });
		expect(screen.queryByRole('link', { name: 'Settings' })).toBeNull();
	});
});
