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
 * matching event from a chosen point on is delivered again. The point is a log entry ("Replay from
 * here", using the change-feed cursor the server lists with it) or, as a fallback, a typed cursor.
 * The server answers an expired cursor with 410, shown as the error.
 */
export class WebhookDeliveriesVM {
	readonly webhook: Webhook;
	readonly canReplay: boolean;
	deliveries = $state<WebhookDelivery[]>([]);
	loaded = $state(false);
	nextPageToken = $state<string | undefined>(undefined);
	/** The typed cursor to replay from (the advanced fallback). */
	replayFrom = $state('');
	/** Where the last accepted replay started, as the log shows it. */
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

	/** Whether `delivery` offers "Replay from here": the caller may replay and the server gave its cursor. */
	canReplayFrom(delivery: WebhookDelivery): boolean {
		return this.canReplay && !!delivery.cursor;
	}

	/** Replays `delivery`'s event and every later matching one; resolves to whether the server accepted it. */
	async replayFromDelivery(delivery: WebhookDelivery): Promise<boolean> {
		if (!this.canReplayFrom(delivery)) return false;
		return this.#replay(delivery.cursor!, `${delivery.kind} ${delivery.webhookId}`);
	}

	/** Asks for a replay from the cursor typed in `replayFrom`; resolves to whether the server accepted it. */
	async replay(): Promise<boolean> {
		const from = this.replayFrom.trim();
		if (!this.canReplay || from === '') return false;
		const done = await this.#replay(from, `cursor ${from}`);
		if (done) this.replayFrom = '';
		return done;
	}

	async #replay(cursor: string, point: string): Promise<boolean> {
		this.replayedFrom = null;
		const done = await this.errors.run(async () => {
			await this.#api.replay(this.webhook.id, cursor);
			this.replayedFrom = point;
			return true;
		});
		return done === true;
	}
}
