/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeWebhooksApi } from '$lib/models/webhooks/FakeWebhooksApi';
import { MANAGE_WEBHOOKS } from '$lib/models/webhooks/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { WebhooksVM } from '$lib/viewmodels/webhooks/WebhooksVM.svelte';
import WebhooksView from './WebhooksView.svelte';

function setup(permissions: readonly string[] = [MANAGE_WEBHOOKS]) {
	const api = new FakeWebhooksApi();
	const copied: string[] = [];
	const vm = new WebhooksVM({
		api,
		files: new FakeDriveApi(),
		permissions: async () => permissions,
		clipboard: { writeText: async (text) => void copied.push(text) },
		timers: new FakeTimers()
	});
	return { api, vm, copied, user: userEvent.setup() };
}

async function renderOpened(vm: WebhooksVM) {
	await vm.open();
	return render(WebhooksView, { vm });
}

describe('WebhooksView', () => {
	it('creates a webhook, shows its secret once, and never again after the dialog closes', async () => {
		const { api, vm, user, copied } = setup();
		await renderOpened(vm);

		await user.click(screen.getByRole('button', { name: 'New webhook' }));
		const dialog = screen.getByRole('dialog', { name: 'New webhook' });
		await user.type(within(dialog).getByLabelText('Target URL'), 'https://hooks.example.com/rd');
		await user.type(within(dialog).getByLabelText('Event kinds'), 'file.created');
		await user.click(within(dialog).getByRole('button', { name: 'Create' }));

		const secret = api.secrets[0]!;
		const shown = screen.getByRole('dialog', { name: 'Webhook created' });
		expect(within(shown).getByLabelText('Signing secret')).toHaveValue(secret);
		await user.click(within(shown).getByRole('button', { name: 'Copy secret' }));
		expect(copied).toEqual([secret]);

		await user.click(within(shown).getByRole('button', { name: 'Done' }));
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(screen.getByTestId('webhook')).toHaveTextContent('https://hooks.example.com/rd');
		expect(screen.getByTestId('webhook')).toHaveTextContent('file.created');
		expect(document.body.innerHTML).not.toContain(secret);

		await user.click(screen.getByRole('button', { name: 'New webhook' }));
		expect(document.body.innerHTML).not.toContain(secret);
	});

	async function createAndShowSecret(api: FakeWebhooksApi, user: ReturnType<typeof userEvent.setup>) {
		await user.click(screen.getByRole('button', { name: 'New webhook' }));
		const dialog = screen.getByRole('dialog', { name: 'New webhook' });
		await user.type(within(dialog).getByLabelText('Target URL'), 'https://hooks.example.com/rd');
		await user.click(within(dialog).getByRole('button', { name: 'Create' }));
		const secret = api.secrets.at(-1)!;
		expect(within(screen.getByRole('dialog', { name: 'Webhook created' })).getByLabelText('Signing secret')).toHaveValue(secret);
		return secret;
	}

	it.each([
		['the Close button', async (user: ReturnType<typeof userEvent.setup>) => {
			await user.click(within(screen.getByRole('dialog', { name: 'Webhook created' })).getByRole('button', { name: 'Close' }));
		}],
		['Escape', async (user: ReturnType<typeof userEvent.setup>) => {
			await user.keyboard('{Escape}');
		}]
	])('forgets the secret when the dialog is closed with %s', async (_, close) => {
		const { api, vm, user } = setup();
		await renderOpened(vm);
		const secret = await createAndShowSecret(api, user);

		await close(user);
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(document.body.innerHTML).not.toContain(secret);
		await user.click(screen.getByRole('button', { name: 'New webhook' }));
		expect(document.body.innerHTML).not.toContain(secret);
	});

	it('hides the create action and every write without drive.webhooks.manage', async () => {
		const { api, vm } = setup([]);
		await api.create({ targetUrl: 'https://a.example/', filter: {} });
		await renderOpened(vm);

		expect(screen.queryByRole('button', { name: 'New webhook' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Edit https://a.example/' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Delete https://a.example/' })).toBeNull();
		expect(screen.getByRole('button', { name: 'Deliveries of https://a.example/' })).toBeInTheDocument();
	});

	it('shows a disabled subscription with its reason, and re-enables it', async () => {
		const { api, vm, user } = setup();
		const { id } = await api.create({ targetUrl: 'https://a.example/', filter: {} });
		api.webhooks[0] = { ...api.webhooks[0]!, status: 'disabled', disabledReason: 'delivery_failures', failingSince: '2026-12-05T09:00:00Z' };
		await renderOpened(vm);

		const row = screen.getByTestId('webhook');
		expect(row).toHaveTextContent('Disabled after 24 hours of failed deliveries');
		expect(row).toHaveTextContent('Failing since');

		await user.click(screen.getByRole('button', { name: 'Enable https://a.example/' }));
		expect(screen.getByTestId('webhook')).toHaveTextContent('Active');
		expect((await api.get(id)).status).toBe('active');
		await user.click(screen.getByRole('button', { name: 'Disable https://a.example/' }));
		expect(screen.getByTestId('webhook')).toHaveTextContent('Disabled by its owner');
	});

	it('edits the target URL', async () => {
		const { api, vm, user } = setup();
		await api.create({ targetUrl: 'https://a.example/', filter: {} });
		await renderOpened(vm);

		await user.click(screen.getByRole('button', { name: 'Edit https://a.example/' }));
		const dialog = screen.getByRole('dialog', { name: 'Edit webhook' });
		const target = within(dialog).getByLabelText('Target URL');
		await user.clear(target);
		await user.type(target, 'https://b.example/');
		await user.click(within(dialog).getByRole('button', { name: 'Save' }));

		expect(screen.queryByRole('dialog')).toBeNull();
		expect(api.webhooks[0]!.targetUrl).toBe('https://b.example/');
	});

	it('deletes after a confirmation', async () => {
		const { api, vm, user } = setup();
		await api.create({ targetUrl: 'https://a.example/', filter: {} });
		await renderOpened(vm);

		await user.click(screen.getByRole('button', { name: 'Delete https://a.example/' }));
		const confirm = screen.getByRole('alertdialog', { name: 'Delete webhook' });
		await user.click(within(confirm).getByRole('button', { name: 'Delete' }));

		expect(api.webhooks).toHaveLength(0);
		expect(screen.getByText('You have no webhooks.')).toBeInTheDocument();
	});

	it('shows the delivery log and replays from an entry or a typed cursor', async () => {
		const { api, vm, user } = setup();
		const { id } = await api.create({ targetUrl: 'https://a.example/', filter: {} });
		api.logs.set(id, [
			{ webhookId: 'msg_2', kind: 'file.renamed', attempt: 2, status: 'failed', responseCode: 503, at: api.now(), cursor: 'cursor-2' },
			{ webhookId: 'msg_1', kind: 'file.created', attempt: 1, status: 'blocked_egress', error: 'private_address', at: api.now() }
		]);
		await renderOpened(vm);

		await user.click(screen.getByRole('button', { name: 'Deliveries of https://a.example/' }));
		const log = screen.getByRole('region', { name: 'Delivery log' });
		const rows = within(log).getAllByTestId('delivery');
		expect(rows[0]).toHaveTextContent('file.renamed');
		expect(rows[0]).toHaveTextContent('HTTP 503');
		expect(rows[1]).toHaveTextContent('Blocked');
		expect(within(rows[1]!).queryByRole('button', { name: /Replay from/ })).toBeNull();

		await user.click(within(rows[0]!).getByRole('button', { name: 'Replay from file.renamed msg_2' }));
		expect(api.replays).toEqual([[id, 'cursor-2']]);
		expect(within(log).getByRole('status')).toHaveTextContent('Replay from file.renamed msg_2 queued.');
		api.replays.length = 0;

		await user.click(within(log).getByText('Replay from a change-feed cursor'));
		await user.type(within(log).getByLabelText('Replay every matching event after cursor'), 'cursor-9');
		await user.click(within(log).getByRole('button', { name: 'Replay' }));
		expect(api.replays).toEqual([[id, 'cursor-9']]);
		expect(within(log).getByRole('status')).toHaveTextContent('Replay from cursor cursor-9 queued.');

		await user.type(within(log).getByLabelText('Replay every matching event after cursor'), 'expired');
		await user.click(within(log).getByRole('button', { name: 'Replay' }));
		expect(within(log).getByRole('alert')).toHaveTextContent('The cursor expired.');
	});

	it('offers no replay without drive.webhooks.manage', async () => {
		const { api, vm, user } = setup([]);
		const { id } = await api.create({ targetUrl: 'https://a.example/', filter: {} });
		api.logs.set(id, [{ webhookId: 'msg_1', kind: 'file.created', attempt: 1, status: 'succeeded', responseCode: 200, at: api.now(), cursor: 'c-1' }]);
		await renderOpened(vm);

		await user.click(screen.getByRole('button', { name: 'Deliveries of https://a.example/' }));
		expect(screen.getByTestId('delivery')).toHaveTextContent('file.created');
		expect(screen.queryByRole('button', { name: 'Replay' })).toBeNull();
		expect(screen.queryByRole('button', { name: /Replay from/ })).toBeNull();
		expect(screen.queryByText('Replay from a change-feed cursor')).toBeNull();
	});
});
