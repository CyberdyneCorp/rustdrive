/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import axe from 'axe-core';
import { describe, expect, it, vi } from 'vitest';
import { FakeAiAdminApi } from '$lib/models/ai/FakeAiAdminApi';
import { ADMIN_AI } from '$lib/models/ai/types';
import Page from '../../../routes/admin/ai/+page.svelte';

const world = vi.hoisted(() => ({ services: null as unknown }));
vi.mock('$lib/di', () => ({ services: () => world.services }));

const ALLOW = 'I have read the notice: allow AI processing';

async function show(change: (api: FakeAiAdminApi) => unknown = () => undefined, permissions = [ADMIN_AI]) {
	const api = new FakeAiAdminApi();
	await change(api);
	api.calls.length = 0;
	world.services = { aiAdmin: api, accessKeys: { caller: async () => ({ permissions }) } };
	// The shell renders every page in its <main>.
	const target = document.body.appendChild(document.createElement('main'));
	const { container } = render(Page, { target });
	await screen.findByRole(permissions.includes(ADMIN_AI) ? 'heading' : 'status', { name: permissions.includes(ADMIN_AI) ? /Provider|AI/ : 'Not authorized' });
	return { api, container };
}

describe('Admin → AI', () => {
	it('requests nothing without the permission', async () => {
		const { api } = await show(undefined, ['drive.admin.quotas']);
		expect(api.calls).toEqual([]);
		expect(screen.queryByRole('button')).toBeNull();
	});

	it('shows the whole notice as text, what is sent, and that it cannot be called back', async () => {
		const notice = `First line.\n<b>bold</b> <img src=x onerror="window.__pwned=1"> https://example.com\n${'long '.repeat(700)}end`;
		const { container } = await show((api) => api.changeNotice(notice, 'c'.repeat(64)));
		expect((await screen.findByTestId('ai-notice')).textContent).toBe(notice);
		expect(container.querySelectorAll('blockquote *')).toHaveLength(0);
		expect(screen.getByText('What was sent cannot be called back.')).toBeInTheDocument();
		expect(screen.getByText(/Never sent: file names/)).toBeInTheDocument();
		expect(screen.getByText(/At most 500 files a day/)).toBeInTheDocument();
	});

	it('warns only when the connection is not encrypted', async () => {
		const view = await show();
		expect(await screen.findByText('The connection to the provider is encrypted.')).toBeInTheDocument();
		expect(screen.queryByRole('note')).toBeNull();
		view.container.remove();
		await show((api) => (api.provider = { ...api.provider!, encryptedTransport: false }));
		expect(await screen.findByRole('note', { name: 'Unencrypted connection' })).toHaveTextContent('The connection to the provider is not encrypted.');
	});

	it('asks again after the notice changed, and only then allows', async () => {
		const { api } = await show();
		const allow = await screen.findByRole('button', { name: ALLOW });
		api.changeNotice('A new notice.', 'b'.repeat(64));
		await userEvent.click(allow);
		expect(await screen.findByRole('alert')).toHaveTextContent('Nothing was allowed.');
		expect(screen.getByTestId('ai-notice')).toHaveTextContent('A new notice.');
		expect(screen.getByTestId('ai-state')).toHaveTextContent('Not allowed');
		await userEvent.click(screen.getByRole('button', { name: ALLOW }));
		expect(screen.getByTestId('ai-state')).toHaveTextContent(/^Allowed$/);
		expect(screen.queryByRole('alert')).toBeNull();
	});

	it('says what a withdrawal deletes before it is confirmed', async () => {
		const { api } = await show((fake) => fake.consent(fake.provider!));
		await userEvent.click(await screen.findByRole('button', { name: 'Withdraw consent' }));
		const dialog = screen.getByRole('dialog', { name: 'Withdraw consent' });
		expect(dialog).toHaveTextContent('All AI insights of your organization are hidden at once and then deleted');
		expect(dialog).toHaveTextContent('labels that people accepted, stay');
		expect(api.calls).toEqual(['status']);
		await userEvent.click(within(dialog).getByRole('button', { name: 'Withdraw and delete insights' }));
		expect(api.calls).toEqual(['status', 'withdraw']);
		expect(screen.getByTestId('ai-state')).toHaveTextContent('Withdrawn');
	});

	it('still offers to withdraw while the operator has the feature off', async () => {
		await show((api) => (api.provider = null));
		expect(await screen.findByText(/has AI processing turned off/)).toBeInTheDocument();
		expect(screen.queryByRole('button', { name: ALLOW })).toBeNull();
		expect(screen.getByRole('button', { name: 'Withdraw consent' })).toBeInTheDocument();
	});

	it('passes an axe check, with its use and the withdrawal dialog', async () => {
		const { container } = await show(async (api) => {
			api.provider = { ...api.provider!, encryptedTransport: false };
			api.usage = [{ day: '2026-12-22', files: 3, inputTokens: 1200, outputTokens: 80 }];
			await api.consent(api.provider);
		});
		await userEvent.click(await screen.findByRole('button', { name: 'Withdraw consent' }));
		const results = await axe.run(container, { rules: { 'color-contrast': { enabled: false } } });
		expect(results.violations.map((violation) => `${violation.id}: ${violation.help}`)).toEqual([]);
		expect(screen.getByTestId('ai-usage-day')).toHaveTextContent('2026-12-22');
	});
});
