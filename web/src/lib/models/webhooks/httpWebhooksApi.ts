import type { Schema } from '$lib/api/generated';
import { jsonBody, requestEmpty, requestJson, segment, withQuery } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';
import type { Webhook } from './types';
import type { WebhooksApi } from './WebhooksApi';

/** The largest page `GET /v1/webhooks` serves. */
export const WEBHOOK_PAGE_SIZE = 1000;
/** Delivery log entries per page: the server's default. */
export const DELIVERY_PAGE_SIZE = 100;

/** WebhooksApi over the REST API (`/v1/webhooks`). */
export function httpWebhooksApi(api: ApiFetch): WebhooksApi {
	const webhook = (webhookId: string) => `/v1/webhooks/${segment(webhookId)}`;

	return {
		async list() {
			const webhooks: Webhook[] = [];
			let pageToken: string | undefined;
			do {
				const path = withQuery('/v1/webhooks', { pageSize: WEBHOOK_PAGE_SIZE, pageToken });
				const page = await requestJson<Schema<'WebhookList'>>(api, path);
				webhooks.push(...page.webhooks);
				pageToken = page.nextPageToken ?? undefined;
			} while (pageToken);
			return webhooks;
		},
		create: (input) => requestJson(api, '/v1/webhooks', jsonBody('POST', input)),
		get: (webhookId) => requestJson(api, webhook(webhookId)),
		update: (webhookId, patch) => requestJson(api, webhook(webhookId), jsonBody('PATCH', patch)),
		remove: (webhookId) => requestEmpty(api, webhook(webhookId), { method: 'DELETE' }),
		async deliveries(webhookId, pageToken) {
			const path = withQuery(`${webhook(webhookId)}/deliveries`, { pageSize: DELIVERY_PAGE_SIZE, pageToken });
			const page = await requestJson<Schema<'WebhookDeliveryList'>>(api, path);
			return { deliveries: page.deliveries, nextPageToken: page.nextPageToken ?? undefined };
		},
		replay: (webhookId, from) => requestEmpty(api, withQuery(`${webhook(webhookId)}/replay`, { from }), { method: 'POST' })
	};
}
