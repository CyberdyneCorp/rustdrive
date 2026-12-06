import type { Schema } from '$lib/api/generated';

/** The permission that lets a user create and change webhook subscriptions (decision C7). */
export const MANAGE_WEBHOOKS = 'drive.webhooks.manage';

/** A subscription as its owner sees it: target, filter, status. Never the secret. */
export type Webhook = Schema<'Webhook'>;
export type WebhookFilter = Schema<'WebhookFilter'>;
export type WebhookStatus = Schema<'WebhookStatus'>;
export type WebhookDisabledReason = Schema<'WebhookDisabledReason'>;

/** `POST /v1/webhooks`. */
export type NewWebhook = Schema<'CreateWebhookRequest'>;
/** `PATCH /v1/webhooks/{id}`: only the fields present change; `active` disables or re-enables. */
export type WebhookPatch = Schema<'UpdateWebhookRequest'>;
/** The answer to creating a subscription: the only time its signing secret is returned. */
export type CreatedWebhook = Schema<'CreatedWebhook'>;

/** One attempt of the delivery log. */
export type WebhookDelivery = Schema<'WebhookDelivery'>;
export type WebhookAttemptStatus = Schema<'WebhookAttemptStatus'>;

/** One page of the delivery log, newest first. */
export interface DeliveryPage {
	deliveries: WebhookDelivery[];
	nextPageToken?: string;
}

/** The longest target URL the API accepts. */
export const MAX_TARGET_URL_LENGTH = 2048;

/** Whether the API could accept `url` as a target: an `https` URL without credentials. */
export function isTargetUrl(url: string): boolean {
	if (url.length > MAX_TARGET_URL_LENGTH) return false;
	try {
		const parsed = new URL(url);
		return parsed.protocol === 'https:' && parsed.username === '' && parsed.password === '';
	} catch {
		return false;
	}
}
