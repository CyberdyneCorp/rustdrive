import type { SitesApi } from '$lib/models/sites/SitesApi';
import { PUBLISH_SITE, type Site, type SitePage } from '$lib/models/sites/types';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { PublishDialogVM } from './PublishDialogVM.svelte';

export interface SitesListDeps {
	api: SitesApi;
	/** The caller's product permissions (`GET /v1/me`). */
	permissions: () => Promise<readonly string[]>;
	timers?: Timers;
}

/** What the server said an unpublish means for the site's target. */
export interface UnpublishNotice {
	slug: string;
	text: string;
}

/**
 * Route `/sites`: the caller's published sites (a tenant admin's: every site of the tenant, as
 * the API filters them), newest first, with target, URL, snapshot date and publisher. Republish
 * opens the publish dialog on the site's folder; unpublish asks first and then removes the site
 * from the list, showing the server's notice (for Arweave: the content stays on the network).
 *
 * Unpublished sites the API still lists are left out; a page that holds only unpublished sites
 * is skipped, so the next live site is reached while a page token remains. The actions are hidden without
 * `drive.site.publish` (and until the permissions are known); the API still answers a direct
 * attempt with 403, and with 403 for a folder the caller does not manage.
 */
export class SitesListVM {
	sites = $state<Site[]>([]);
	loaded = $state(false);
	nextPageToken = $state<string | undefined>(undefined);
	canPublish = $state(false);
	/** The site whose unpublish awaits confirmation. */
	confirming = $state<Site | null>(null);
	notice = $state<UnpublishNotice | null>(null);
	/** The open republish dialog. */
	publishing = $state<PublishDialogVM | null>(null);
	readonly errors: ErrorPresenterVM;
	readonly #deps: SitesListDeps;

	constructor(deps: SitesListDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	/** Loads the first page and the permissions; a failed permission lookup keeps the actions hidden. */
	async open(): Promise<void> {
		await this.errors.run(async () => {
			const [permissions, page] = await Promise.allSettled([this.#deps.permissions(), this.#livePage()]);
			this.canPublish = permissions.status === 'fulfilled' && permissions.value.includes(PUBLISH_SITE);
			if (page.status === 'rejected') throw page.reason;
			this.sites = page.value.sites;
			this.nextPageToken = page.value.nextPageToken;
			this.loaded = true;
		});
	}

	async loadMore(): Promise<void> {
		const token = this.nextPageToken;
		if (!token) return;
		await this.errors.run(async () => {
			const page = await this.#livePage(token);
			const fresh = page.sites.filter((site) => !this.sites.some((known) => known.id === site.id));
			this.sites = [...this.sites, ...fresh];
			this.nextPageToken = page.nextPageToken;
		});
	}

	republish(site: Site): void {
		if (!this.canPublish) return;
		this.publishing = new PublishDialogVM({
			api: this.#deps.api,
			folderId: site.folderId,
			site,
			onPublished: (updated) => this.#replace(updated),
			timers: this.#deps.timers
		});
	}

	closePublish(): void {
		this.publishing = null;
	}

	askUnpublish(site: Site): void {
		if (this.canPublish) this.confirming = site;
	}

	cancelUnpublish(): void {
		this.confirming = null;
	}

	async confirmUnpublish(): Promise<void> {
		const site = this.confirming;
		if (!site) return;
		await this.errors.run(async () => {
			const done = await this.#deps.api.unpublish(site.folderId);
			this.sites = this.sites.filter((s) => s.id !== site.id);
			this.notice = { slug: site.slug, text: done.notice };
			this.confirming = null;
		});
	}

	dismissNotice(): void {
		this.notice = null;
	}

	/** The next page with a live site on it, or the last page; its sites are the live ones. */
	async #livePage(pageToken?: string): Promise<SitePage> {
		let page = await this.#deps.api.list(pageToken);
		while (live(page.sites).length === 0 && page.nextPageToken) page = await this.#deps.api.list(page.nextPageToken);
		return { sites: live(page.sites), nextPageToken: page.nextPageToken };
	}

	/** A republish keeps the site's ID; it moves to the top (newest first). */
	#replace(updated: Site): void {
		this.sites = [updated, ...this.sites.filter((s) => s.id !== updated.id)];
	}
}

function live(sites: Site[]): Site[] {
	return sites.filter((site) => site.state !== 'unpublished');
}
