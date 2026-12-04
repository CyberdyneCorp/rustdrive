import { expiresAfterDays, isoTime } from '$lib/models/sharing/expiry';
import type { LinkRole, LinksApi, ShareLink } from '$lib/models/sharing/LinksApi';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { absoluteUrl, type Clipboard } from '../share/shareSupport';

/** The link form. Empty optional fields are `null` (or `''` for the password). */
export interface LinkDraft {
	role: LinkRole;
	expiresInDays: number | null;
	password: string;
	maxDownloads: number | null;
}

export const EMPTY_LINK_DRAFT: LinkDraft = { role: 'view', expiresInDays: null, password: '', maxDownloads: null };

export interface LinkManagerDeps {
	links: LinksApi;
	clipboard: Clipboard;
	/** The app's origin, for link URLs the API answers as paths. */
	origin: string;
	now?: () => number;
	timers?: Timers;
}

function positiveWhole(value: number | null): boolean {
	return value === null || (Number.isInteger(value) && value > 0);
}

/** Why the draft cannot be sent, or null. */
export function linkDraftProblem(draft: LinkDraft): string | null {
	if (!positiveWhole(draft.expiresInDays)) return 'Expiry must be a whole number of days, 1 or more.';
	if (!positiveWhole(draft.maxDownloads)) return 'The download limit must be a whole number, 1 or more.';
	return null;
}

/**
 * The share links of one node: list, create, revoke (a revoked link stays listed as revoked).
 * A new link's URL is shown once: it stays in
 * `createdUrl` until `forgetCreated` (the dialog closing), and no later read returns it.
 */
export class LinkManagerVM {
	links = $state<ShareLink[]>([]);
	nextPageToken = $state<string | undefined>(undefined);
	/** The URL of the link just created; the only time it is known. */
	createdUrl = $state<string | null>(null);
	copied = $state(false);
	formError = $state<string | null>(null);
	readonly errors: ErrorPresenterVM;
	readonly #deps: LinkManagerDeps;
	#fileId: string | null = null;

	constructor(deps: LinkManagerDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	async open(fileId: string): Promise<void> {
		this.#fileId = fileId;
		await this.errors.run(async () => {
			const page = await this.#deps.links.listLinks(fileId);
			this.links = page.items;
			this.nextPageToken = page.nextPageToken;
		});
	}

	async loadMore(): Promise<void> {
		const fileId = this.#fileId;
		const pageToken = this.nextPageToken;
		if (!fileId || !pageToken) return;
		await this.errors.run(async () => {
			const page = await this.#deps.links.listLinks(fileId, pageToken);
			this.links = [...this.links, ...page.items];
			this.nextPageToken = page.nextPageToken;
		});
	}

	/** Creates a link; resolves to whether it was created (its URL is then in `createdUrl`). */
	async create(draft: LinkDraft): Promise<boolean> {
		const fileId = this.#fileId;
		this.formError = linkDraftProblem(draft);
		if (!fileId || this.formError) return false;
		const request = this.#request(draft);
		const done = await this.errors.run(async () => {
			const created = await this.#deps.links.createLink(fileId, request);
			this.links = [created.link, ...this.links];
			this.createdUrl = absoluteUrl(created.url, this.#deps.origin);
			this.copied = false;
			return true;
		});
		return done === true;
	}

	async copy(): Promise<void> {
		const url = this.createdUrl;
		if (!url) return;
		await this.errors.run(async () => {
			await this.#deps.clipboard.writeText(url);
			this.copied = true;
		});
	}

	/** Drops the new link's URL for good. */
	forgetCreated(): void {
		this.createdUrl = null;
		this.copied = false;
	}

	async revoke(link: ShareLink): Promise<void> {
		await this.errors.run(async () => {
			await this.#deps.links.revokeLink(link.id);
			const revokedAt = isoTime(this.#now());
			this.links = this.links.map((l) => (l.id === link.id ? { ...l, revokedAt } : l));
		});
	}

	#now(): number {
		return (this.#deps.now ?? Date.now)();
	}

	#request(draft: LinkDraft) {
		return {
			role: draft.role,
			expiresAt: expiresAfterDays(this.#now(), draft.expiresInDays),
			maxDownloads: draft.maxDownloads,
			password: draft.password === '' ? null : draft.password
		};
	}
}
