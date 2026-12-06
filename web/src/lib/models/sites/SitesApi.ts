import type { PublishSiteRequest, Site, SitePage, SitePreview, UnpublishedSite } from './types';

/**
 * Published sites (site-publishing spec, `/v1/folders/{folderId}/site`, `/v1/sites`). Failures
 * reject with ApiError: 404 for a folder the caller cannot read, 403 without
 * `drive.site.publish` or manage access, 409 `slug_taken`, 409 `confirmation_invalid` for a
 * used, expired or mismatched token (also when the folder changed since the preview), 413 when
 * the folder is over the limits, 422 for a custom domain on a target other than IPFS, 503 when
 * the target is off.
 *
 * Publishing is two calls: `preview` publishes nothing and returns what would become public with
 * a single-use confirmation token; `publish` sends that token back. Views render the preview as
 * the server sent it and never count files themselves.
 */
export interface SitesApi {
	preview(folderId: string, request: PublishSiteRequest): Promise<SitePreview>;
	publish(folderId: string, request: PublishSiteRequest, confirmationToken: string): Promise<Site>;
	/** The folder's live site. */
	get(folderId: string): Promise<Site>;
	unpublish(folderId: string): Promise<UnpublishedSite>;
	/** The caller's sites (every site of the tenant for an admin), newest first. */
	list(pageToken?: string): Promise<SitePage>;
}
