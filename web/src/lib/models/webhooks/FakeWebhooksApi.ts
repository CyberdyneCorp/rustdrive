import { fail, forbidden, notFound, pageOfItems } from '../fakeRules';
import type { WebhooksApi } from './WebhooksApi';
import {
	isTargetUrl,
	type CreatedWebhook,
	type DeliveryPage,
	type NewWebhook,
	type Webhook,
	type WebhookDelivery,
	type WebhookPatch
} from './types';

/** Deliveries per page of `deliveries()`. */
export const FAKE_DELIVERY_PAGE_SIZE = 50;

/**
 * In-memory subscriptions with the server's rules (decisions C7, C8, C11): writes need
 * `canManage` (403), a target that is not a credential-free `https` URL or names a host in
 * `blockedHosts` is 422 `egress_blocked`, a filter naming a drive or folder outside `readable` is
 * 404, an unknown subscription is 404, and the secret is returned by `create` only.
 */
export class FakeWebhooksApi implements WebhooksApi {
	/** Subscriptions, oldest first. */
	readonly webhooks: Webhook[] = [];
	/** The delivery log of each subscription, newest first. */
	readonly logs = new Map<string, WebhookDelivery[]>();
	/** Every secret handed out, for asserting it is nowhere else. */
	readonly secrets: string[] = [];
	/** Every replay, as `[webhookId, from]`. */
	readonly replays: [string, string][] = [];
	/** Drive and folder IDs the caller can read; a filter naming another is 404. */
	readonly readable = new Set<string>();
	/** Hosts the egress guard refuses (private or outside the allowlist). */
	readonly blockedHosts = new Set<string>(['10.0.0.5', '169.254.169.254', 'localhost']);
	/** Whether the caller holds `drive.webhooks.manage`. */
	canManage = true;
	owner = 'ada';
	now = () => '2026-12-06T10:00:00Z';
	#next = 1;

	async list(): Promise<Webhook[]> {
		return [...this.webhooks].reverse();
	}

	async create(input: NewWebhook): Promise<CreatedWebhook> {
		if (!this.canManage) forbidden();
		this.#checkTarget(input.targetUrl);
		const filter = input.filter ?? {};
		this.#checkFilter([...(filter.driveIds ?? []), ...(filter.folderIds ?? [])]);
		const n = this.#next++;
		const webhook: Webhook = {
			id: `00000000-0000-0000-0000-${String(n).padStart(12, '0')}`,
			owner: this.owner,
			targetUrl: input.targetUrl,
			filter,
			status: 'active',
			createdAt: this.now(),
			updatedAt: this.now()
		};
		const secret = `whsec_${btoa(`secret-${n}`.padEnd(32, '.'))}`;
		this.webhooks.push(webhook);
		this.secrets.push(secret);
		return { ...webhook, secret };
	}

	async get(webhookId: string): Promise<Webhook> {
		return this.#find(webhookId);
	}

	async update(webhookId: string, patch: WebhookPatch): Promise<Webhook> {
		if (!this.canManage) forbidden();
		const webhook = this.#find(webhookId);
		if (patch.targetUrl != null) this.#checkTarget(patch.targetUrl);
		if (patch.filter != null) this.#checkFilter([...(patch.filter.driveIds ?? []), ...(patch.filter.folderIds ?? [])]);
		const updated: Webhook = {
			...webhook,
			...(patch.targetUrl != null && { targetUrl: patch.targetUrl }),
			...(patch.filter != null && { filter: patch.filter }),
			...activation(patch.active),
			updatedAt: this.now()
		};
		this.webhooks[this.webhooks.indexOf(webhook)] = updated;
		return updated;
	}

	async remove(webhookId: string): Promise<void> {
		if (!this.canManage) forbidden();
		const webhook = this.#find(webhookId);
		this.webhooks.splice(this.webhooks.indexOf(webhook), 1);
		this.logs.delete(webhookId);
	}

	async deliveries(webhookId: string, pageToken?: string): Promise<DeliveryPage> {
		this.#find(webhookId);
		const page = pageOfItems(this.logs.get(webhookId) ?? [], FAKE_DELIVERY_PAGE_SIZE, pageToken);
		return { deliveries: page.items, nextPageToken: page.nextPageToken };
	}

	async replay(webhookId: string, from: string): Promise<void> {
		if (!this.canManage) forbidden();
		this.#find(webhookId);
		if (from === 'expired') fail(410, 'cursor_expired', 'The cursor expired.');
		this.replays.push([webhookId, from]);
	}

	#find(webhookId: string): Webhook {
		return this.webhooks.find((w) => w.id === webhookId) ?? notFound();
	}

	#checkTarget(url: string): void {
		// As in production: plain http is refused (the server's egress.allow_http is off).
		const blocked = !isTargetUrl(url) || new URL(url).protocol !== 'https:' || this.blockedHosts.has(new URL(url).hostname);
		if (blocked) fail(422, 'egress_blocked', 'The target is not reachable from Rustdrive.');
	}

	#checkFilter(ids: string[]): void {
		if (ids.some((id) => !this.readable.has(id))) notFound();
	}
}

/** The status change a `PATCH` with `active` makes. */
function activation(active: boolean | null | undefined): Partial<Webhook> {
	if (active == null) return {};
	return active
		? { status: 'active', disabledReason: null, failingSince: null }
		: { status: 'disabled', disabledReason: 'owner' };
}
