import type { Schema } from '$lib/api/generated';

/** The permission that lets a user publish a folder as a public website (decision C3). */
export const PUBLISH_SITE = 'drive.site.publish';

export type Site = Schema<'Site'>;
export type SiteTarget = Schema<'SiteTarget'>;
export type SiteState = Schema<'SiteState'>;
/** What the user asked for: target, slug, options. Never the file count or size. */
export type PublishSiteRequest = Omit<Schema<'PublishSiteRequest'>, 'confirmationToken'>;
/** The server's preview: file count, skipped files, size, URL, notices and the token. */
export type SitePreview = Schema<'SitePreview'>;
export type UnpublishedSite = Schema<'UnpublishedSite'>;

/** One page of the sites list, newest first. */
export interface SitePage {
	sites: Site[];
	nextPageToken?: string;
}

/** The change-feed kinds of a folder's site (decision C4). */
export const SITE_EVENT_KINDS: readonly string[] = ['site.published', 'site.unpublished', 'site.publish_failed'];

/** Names that look like the operator's own services; the server refuses them (and its own list). */
export const RESERVED_SLUGS: readonly string[] = ['www', 'api', 'app', 'admin', 'mail', 'static'];

const SLUG = /^[a-z0-9](?:[a-z0-9-]{1,61}[a-z0-9])$/;

/**
 * Whether the server could accept `slug`: 3 to 63 characters of `a-z`, `0-9` and `-`, starting
 * and ending with a letter or digit, not reserved and not an IDNA label. Uniqueness is the
 * server's to decide (409 `slug_taken`).
 */
export function isSiteSlug(slug: string): boolean {
	return SLUG.test(slug) && !RESERVED_SLUGS.includes(slug) && !slug.startsWith('xn--');
}

/** Custom domains are accepted for the IPFS target only, through DNSLink (decision C17). */
export function acceptsCustomDomain(target: SiteTarget): boolean {
	return target === 'ipfs';
}
