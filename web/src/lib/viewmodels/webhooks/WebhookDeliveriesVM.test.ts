import { describe, expect, it } from 'vitest';
import { FAKE_DELIVERY_PAGE_SIZE, FakeWebhooksApi } from '$lib/models/webhooks/FakeWebhooksApi';
import type { WebhookDelivery } from '$lib/models/webhooks/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { WebhookDeliveriesVM } from './WebhookDeliveriesVM.svelte';

async function setup(entries: number, canReplay = true) {
	const api = new FakeWebhooksApi();
	const webhook = await api.create({ targetUrl: 'https://a.example/', filter: {} });
	const entry: WebhookDelivery = { webhookId: 'msg_1', kind: 'file.created', attempt: 1, status: 'failed', responseCode: 503, at: api.now() };
	api.logs.set(
		webhook.id,
		Array.from({ length: entries }, (_, i) => ({ ...entry, attempt: i + 1 }))
	);
	const vm = new WebhookDeliveriesVM({ api, webhook, canReplay, timers: new FakeTimers() });
	return { api, vm };
}

describe('WebhookDeliveriesVM', () => {
	it('loads the log a page at a time', async () => {
		const { vm } = await setup(FAKE_DELIVERY_PAGE_SIZE + 5);
		await vm.open();
		expect(vm.loaded).toBe(true);
		expect(vm.deliveries).toHaveLength(FAKE_DELIVERY_PAGE_SIZE);
		expect(vm.nextPageToken).toBeDefined();

		await vm.loadMore();
		expect(vm.deliveries).toHaveLength(FAKE_DELIVERY_PAGE_SIZE + 5);
		expect(vm.nextPageToken).toBeUndefined();
		await vm.loadMore();
		expect(vm.deliveries).toHaveLength(FAKE_DELIVERY_PAGE_SIZE + 5);
	});

	it('replays from a cursor', async () => {
		const { api, vm } = await setup(0);
		vm.replayFrom = '  cursor-7 ';
		expect(await vm.replay()).toBe(true);
		expect(api.replays).toEqual([[vm.webhook.id, 'cursor-7']]);
		expect(vm.replayedFrom).toBe('cursor cursor-7');
		expect(vm.replayFrom).toBe('');
	});

	it('replays from a log entry with the cursor the server listed for it', async () => {
		const { api, vm } = await setup(2);
		api.logs.get(vm.webhook.id)![0]!.cursor = 'cursor-41';
		await vm.open();
		const [withCursor, withoutCursor] = vm.deliveries;
		expect(vm.canReplayFrom(withCursor!)).toBe(true);
		expect(vm.canReplayFrom(withoutCursor!)).toBe(false);

		expect(await vm.replayFromDelivery(withoutCursor!)).toBe(false);
		expect(await vm.replayFromDelivery(withCursor!)).toBe(true);
		expect(api.replays).toEqual([[vm.webhook.id, 'cursor-41']]);
		expect(vm.replayedFrom).toBe('file.created msg_1');
	});

	it('offers no replay from an entry without the permission', async () => {
		const { api, vm } = await setup(1, false);
		api.logs.get(vm.webhook.id)![0]!.cursor = 'cursor-41';
		await vm.open();
		expect(vm.canReplayFrom(vm.deliveries[0]!)).toBe(false);
		expect(await vm.replayFromDelivery(vm.deliveries[0]!)).toBe(false);
		expect(api.replays).toEqual([]);
	});

	it('shows an expired cursor as the error', async () => {
		const { api, vm } = await setup(0);
		vm.replayFrom = 'expired';
		expect(await vm.replay()).toBe(false);
		expect(vm.errors.error).toMatchObject({ status: 410, code: 'cursor_expired' });
		expect(vm.replayedFrom).toBeNull();
		expect(vm.replayFrom).toBe('expired');
		expect(api.replays).toEqual([]);
	});

	it('sends nothing without a cursor or without the permission', async () => {
		const { api, vm } = await setup(0, false);
		vm.replayFrom = 'cursor-1';
		expect(await vm.replay()).toBe(false);
		const { vm: blank } = await setup(0);
		expect(await blank.replay()).toBe(false);
		expect(api.replays).toEqual([]);
	});
});
