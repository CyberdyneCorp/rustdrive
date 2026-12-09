import { allows, fail, forbidden, invalid, notFound, pageOfItems, type FileAccess } from '../fakeRules';
import type { SitesApi } from './SitesApi';
import {
	acceptsCustomDomain,
	isSiteSlug,
	type PublishSiteRequest,
	type Site,
	type SitePage,
	type SitePreview,
	type UnpublishedSite
} from './types';

const NOTICES: Record<string, string> = {
	rustdrive: 'Unpublished sites stop serving within 60 seconds.',
	ipfs: 'The old IPNS record may resolve until it expires.',
	arweave: 'The content remains permanently available on Arweave.'
};

/**
 * In-memory sites with the server's rules: an unreadable folder is 404; publishing needs
 * `drive.site.publish` and manage access (403); a slug must be valid (400) and free among live
 * sites other than the folder's own (409 `slug_taken`); custom domains are for IPFS only, listings
 * for the Rustdrive target only and an ArNS name for Arweave only (422);
 * republishing updates the folder's live site in place and keeps its target (409); a preview issues a
 * single-use token bound to the folder, the request and the file count, so a publish with any
 * other token, or after the folder changed, is 409 `confirmation_invalid`.
 */
export class FakeSitesApi implements SitesApi {
	/** Folders the caller can open, with the access it holds and the live files in them. */
	readonly folders = new Map<string, { access: FileAccess; files: number; bytes: number; skipped: number }>();
	readonly sites: Site[] = [];
	/** Whether the caller holds `drive.site.publish`. */
	canPublish = true;
	/** Every publish call that reached the server (sent a token). */
	readonly publishCalls: string[] = [];
	now = () => '2026-12-06T10:00:00Z';
	#tokens = new Map<string, string>();
	#next = 1;

	addFolder(folderId: string, access: FileAccess = 'manage', files = 3, bytes = 300, skipped = 0): void {
		this.folders.set(folderId, { access, files, bytes, skipped });
	}

	async preview(folderId: string, request: PublishSiteRequest): Promise<SitePreview> {
		const folder = this.#manageable(folderId);
		this.#check(folderId, request);
		const token = `token-${this.#next++}`;
		this.#tokens.set(token, this.#binding(folderId, request, folder.files));
		return {
			target: request.target,
			slug: request.slug,
			url: `https://${request.slug}.sites.localhost`,
			fileCount: folder.files,
			totalBytes: folder.bytes,
			skipped: folder.skipped,
			cost: request.target === 'arweave' ? String(folder.bytes) : undefined,
			permanent: request.target === 'arweave',
			notice: 'The files become public in plaintext.',
			confirmationToken: token,
			expiresAt: '2026-12-06T10:10:00Z'
		};
	}

	async publish(folderId: string, request: PublishSiteRequest, confirmationToken: string): Promise<Site> {
		const folder = this.#manageable(folderId);
		this.publishCalls.push(folderId);
		if (this.#tokens.get(confirmationToken) !== this.#binding(folderId, request, folder.files)) {
			fail(409, 'confirmation_invalid', 'The confirmation token is invalid, used or expired.');
		}
		this.#tokens.delete(confirmationToken);
		this.#check(folderId, request);
		const live = this.#live(folderId);
		const site: Site = {
			id: live?.id ?? `site-${this.#next++}`,
			folderId,
			slug: request.slug,
			target: request.target,
			state: request.target === 'rustdrive' ? 'published' : 'building',
			url: `https://${request.slug}.sites.localhost`,
			fileCount: folder.files,
			spaFallback: request.spaFallback ?? false,
			listings: request.listings ?? false,
			customDomain: request.customDomain,
			arnsName: request.arnsName,
			publishedBy: 'ada',
			publishedAt: this.now()
		};
		if (live) this.sites.splice(this.sites.indexOf(live), 1);
		this.sites.unshift(site);
		return structuredClone(site);
	}

	async get(folderId: string): Promise<Site> {
		this.#folder(folderId);
		return structuredClone(this.#live(folderId) ?? notFound());
	}

	async unpublish(folderId: string): Promise<UnpublishedSite> {
		this.#manageable(folderId);
		const site = this.#live(folderId) ?? notFound();
		site.state = 'unpublished';
		site.unpublishedAt = this.now();
		return { site: structuredClone(site), notice: NOTICES[site.target] ?? '' };
	}

	async list(pageToken?: string): Promise<SitePage> {
		const page = pageOfItems(this.sites, 100, pageToken);
		return { sites: structuredClone(page.items), nextPageToken: page.nextPageToken };
	}

	#check(folderId: string, request: PublishSiteRequest): void {
		if (!isSiteSlug(request.slug)) invalid('Invalid site slug.');
		if (request.customDomain && !acceptsCustomDomain(request.target)) {
			fail(422, 'invalid_request', 'Custom domains are for the IPFS target only.');
		}
		if (request.listings && request.target !== 'rustdrive') fail(422, 'invalid_request', 'Listings are for the Rustdrive target only.');
		if (request.arnsName && request.target !== 'arweave') fail(422, 'invalid_request', 'ArNS names are for the Arweave target only.');
		const live = this.#live(folderId);
		if (live && live.target !== request.target) fail(409, 'conflict', 'Unpublish the site before changing its target.');
		const taken = this.sites.some((s) => s.slug === request.slug && s.state !== 'unpublished' && s.folderId !== folderId);
		if (taken) fail(409, 'slug_taken', 'Another site uses this slug.');
	}

	#binding(folderId: string, request: PublishSiteRequest, files: number): string {
		return JSON.stringify([folderId, request.target, request.slug, request.customDomain ?? null, files]);
	}

	#live(folderId: string): Site | undefined {
		return this.sites.find((s) => s.folderId === folderId && s.state !== 'unpublished');
	}

	#folder(folderId: string) {
		return this.folders.get(folderId) ?? notFound();
	}

	#manageable(folderId: string) {
		const folder = this.#folder(folderId);
		if (!this.canPublish || !allows(folder.access, 'manage')) forbidden();
		return folder;
	}
}
