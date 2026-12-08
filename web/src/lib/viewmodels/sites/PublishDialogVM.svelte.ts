import { ApiError } from '$lib/models/problem';
import type { SitesApi } from '$lib/models/sites/SitesApi';
import { acceptsCustomDomain, isSiteSlug, type PublishSiteRequest, type Site, type SitePreview, type SiteTarget } from '$lib/models/sites/types';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';

export const SLUG_HINT = 'Use 3 to 63 lowercase letters, digits and hyphens, starting and ending with a letter or digit.';

export interface PublishDialogDeps {
	api: Pick<SitesApi, 'get' | 'preview' | 'publish'>;
	folderId: string;
	/** The folder's live site when the caller already has it (republish from the sites list). */
	site?: Site;
	/** Called with the site a confirmed publish returned. */
	onPublished?: (site: Site) => void;
	timers?: Timers;
}

/** A preview and the exact request it was made for: the token is bound to that request. */
interface Previewed {
	request: PublishSiteRequest;
	preview: SitePreview;
}

function isNotFound(error: unknown): boolean {
	return error instanceof ApiError && error.status === 404;
}

/**
 * The publish dialog of one folder (site-publishing spec, decision C23): target, slug, custom
 * domain (IPFS target only, C17) and SPA fallback, then the server's preview and the
 * confirmation.
 *
 * Publishing is two calls. `loadPreview` asks the server what would become public (file count,
 * skipped files, URL, notices, an Arweave cost) and gets a single-use confirmation token;
 * `confirm` sends that token back with the request the preview was made for. The dialog renders
 * the preview as the server sent it and counts nothing itself. Changing any field hides the
 * preview, so a confirmation always matches what is on screen. For an Arweave (permanent) publish
 * the confirm action stays disabled until the user types the slug.
 *
 * A folder that already has a live site is republished: its target is kept (the server refuses
 * another one) and its options are the starting values. Options the dialog does not edit
 * (directory listings, an ArNS name) are sent back unchanged, since the server builds the
 * republished site from the request.
 */
export class PublishDialogVM {
	target = $state<SiteTarget>('rustdrive');
	slug = $state('');
	customDomain = $state('');
	spaFallback = $state(false);
	/** What the user typed to confirm a permanent publish. */
	typedSlug = $state('');
	/** The folder's live site, once known: the dialog then republishes it. */
	existing = $state<Site | null>(null);
	formError = $state<string | null>(null);
	/** The site a confirmed publish returned. */
	published = $state<Site | null>(null);
	/** True while `open` looks up the folder's live site: the form waits for its values. */
	loading = $state(false);
	readonly errors: ErrorPresenterVM;
	readonly #deps: PublishDialogDeps;
	#previewed = $state<Previewed | null>(null);

	constructor(deps: PublishDialogDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
		if (deps.site) this.#startFrom(deps.site);
	}

	/** Looks up the folder's live site (none: 404) unless the caller passed it. */
	async open(): Promise<void> {
		if (this.existing) return;
		this.loading = true;
		try {
			await this.errors.run(async () => {
				const site = await this.#deps.api.get(this.#deps.folderId).catch((error: unknown) => {
					if (isNotFound(error)) return null;
					throw error;
				});
				if (site) this.#startFrom(site);
			});
		} finally {
			this.loading = false;
		}
	}

	/** A republish keeps the site's target. */
	get targetLocked(): boolean {
		return this.existing !== null;
	}

	get offersCustomDomain(): boolean {
		return acceptsCustomDomain(this.target);
	}

	/** The server's preview of the current fields; null once any field changed since. */
	get preview(): SitePreview | null {
		const previewed = this.#previewed;
		if (!previewed || JSON.stringify(previewed.request) !== JSON.stringify(this.request())) return null;
		return previewed.preview;
	}

	/** Whether the confirmation needs the typed slug: a permanent (Arweave) publish. */
	get needsTypedSlug(): boolean {
		const preview = this.preview;
		return preview !== null && (preview.permanent || preview.target === 'arweave');
	}

	get canConfirm(): boolean {
		const preview = this.preview;
		if (!preview || this.errors.busy || this.published) return false;
		return !this.needsTypedSlug || this.typedSlug.trim() === preview.slug;
	}

	setTarget(target: SiteTarget): void {
		if (this.targetLocked) return;
		this.target = target;
		if (!acceptsCustomDomain(target)) this.customDomain = '';
	}

	/**
	 * The request the fields describe; a custom domain only for the IPFS target. A republish keeps
	 * the site's listings (Rustdrive target) and ArNS name (Arweave target).
	 */
	request(): PublishSiteRequest {
		const request: PublishSiteRequest = { target: this.target, slug: this.slug.trim(), spaFallback: this.spaFallback };
		const domain = this.customDomain.trim();
		if (domain && this.offersCustomDomain) request.customDomain = domain;
		if (this.existing?.listings && this.target === 'rustdrive') request.listings = true;
		if (this.existing?.arnsName && this.target === 'arweave') request.arnsName = this.existing.arnsName;
		return request;
	}

	/** Asks the server what would become public; publishes nothing. */
	async loadPreview(): Promise<void> {
		const request = this.request();
		this.formError = isSiteSlug(request.slug) ? null : SLUG_HINT;
		if (this.formError) return;
		this.typedSlug = '';
		await this.errors.run(async () => {
			const preview = await this.#deps.api.preview(this.#deps.folderId, request);
			this.#previewed = { request, preview };
		});
	}

	/**
	 * Publishes with the preview's token. Any failure drops the preview and offers no retry: the
	 * token is single-use, and a new preview must match what is on screen.
	 */
	async confirm(): Promise<void> {
		const previewed = this.#previewed;
		if (!previewed || !this.canConfirm) return;
		this.#previewed = null;
		const site = await this.errors.run(() =>
			this.#deps.api.publish(this.#deps.folderId, previewed.request, previewed.preview.confirmationToken)
		);
		if (!site) {
			if (this.errors.error) this.errors.error = { ...this.errors.error, retryable: false };
			return;
		}
		this.published = site;
		this.#deps.onPublished?.(site);
	}

	#startFrom(site: Site): void {
		this.existing = site;
		this.target = site.target;
		this.slug = site.slug;
		this.customDomain = site.customDomain ?? '';
		this.spaFallback = site.spaFallback;
	}
}
