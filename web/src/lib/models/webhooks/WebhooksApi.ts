import type { CreatedWebhook, DeliveryPage, NewWebhook, Webhook, WebhookPatch } from './types';

/**
 * Webhook subscriptions (webhooks spec, `/v1/webhooks`). Failures reject with ApiError: 403
 * without `drive.webhooks.manage` (writes), 404 for a subscription the caller neither owns nor
 * administers and for a filter naming an unreadable drive or folder, 422 `egress_blocked` for a
 * target the egress guard refuses, 410 for an expired replay cursor.
 */
export interface WebhooksApi {
	/** The caller's subscriptions (a tenant admin's: every one), newest first. */
	list(): Promise<Webhook[]>;
	/** Creates a subscription; the answer holds its signing secret, which no later call returns. */
	create(input: NewWebhook): Promise<CreatedWebhook>;
	get(webhookId: string): Promise<Webhook>;
	update(webhookId: string, patch: WebhookPatch): Promise<Webhook>;
	remove(webhookId: string): Promise<void>;
	/** One page of the delivery log, newest first. */
	deliveries(webhookId: string, pageToken?: string): Promise<DeliveryPage>;
	/** Delivers every matching event after the change-feed cursor `from` again. */
	replay(webhookId: string, from: string): Promise<void>;
}
