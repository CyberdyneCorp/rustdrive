import type { Webhook, WebhookDelivery } from '$lib/models/webhooks/types';
import type { WebhooksApi } from '$lib/models/webhooks/WebhooksApi';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';

export interface WebhookDeliveriesDeps {
	api: Pick<WebhooksApi, 'deliveries' | 'replay'>;
	webhook: Webhook;
	/** Whether the caller holds `drive.webhooks.manage`: replay is hidden otherwise. */
	canReplay: boolean;
	timers?: Timers;
}

/**
 * One subscription's delivery log, newest first, a page at a time, and the replay action: every
 * matching event after a change-feed cursor is delivered again. The server answers an expired
 * cursor with 410, shown as the error.
 */
export class WebhookDeliveriesVM {
	readonly webhook: Webhook;
	readonly canReplay: boolean;
	deliveries = $state<WebhookDelivery[]>([]);
	loaded = $state(false);
	nextPageToken = $state<string | undefined>(undefined);
	/** The cursor to replay from. */
	replayFrom = $state('');
	/** The cursor of the last accepted replay. */
	replayedFrom = $state<string | null>(null);
	readonly errors: ErrorPresenterVM;
	readonly #api: WebhookDeliveriesDeps['api'];

	constructor(deps: WebhookDeliveriesDeps) {
		this.webhook = deps.webhook;
		this.canReplay = deps.canReplay;
		this.#api = deps.api;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	/** Loads the newest page again. */
	async open(): Promise<void> {
		await this.errors.run(async () => {
			const page = await this.#api.deliveries(this.webhook.id);
			this.deliveries = page.deliveries;
			this.nextPageToken = page.nextPageToken;
			this.loaded = true;
		});
	}

	/** Appends the next, older page. */
	async loadMore(): Promise<void> {
		const token = this.nextPageToken;
		if (!token) return;
		await this.errors.run(async () => {
			const page = await this.#api.deliveries(this.webhook.id, token);
			this.deliveries = [...this.deliveries, ...page.deliveries];
			this.nextPageToken = page.nextPageToken;
		});
	}

	/** Asks for a replay from `replayFrom`; resolves to whether the server accepted it. */
	async replay(): Promise<boolean> {
		const from = this.replayFrom.trim();
		if (!this.canReplay || from === '') return false;
		this.replayedFrom = null;
		const done = await this.errors.run(async () => {
			await this.#api.replay(this.webhook.id, from);
			this.replayedFrom = from;
			this.replayFrom = '';
			return true;
		});
		return done === true;
	}
}
