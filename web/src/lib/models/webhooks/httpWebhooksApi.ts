import type { ApiFetch } from '../http/apiFetch';
import { notYetAvailable } from '../notYetAvailable';
import type { WebhooksApi } from './WebhooksApi';

/**
 * WebhooksApi over the REST API. A contract stub until W2-WEB-ADMIN writes the HTTP calls: every
 * method rejects with 501 `not_implemented`, as the server's routes do until W2-WEBHOOKS lands.
 */
export function httpWebhooksApi(_api: ApiFetch): WebhooksApi {
	return {
		list: () => notYetAvailable('webhooks'),
		create: () => notYetAvailable('webhooks'),
		get: () => notYetAvailable('webhooks'),
		update: () => notYetAvailable('webhooks'),
		remove: () => notYetAvailable('webhooks'),
		deliveries: () => notYetAvailable('webhooks'),
		replay: () => notYetAvailable('webhooks')
	};
}
