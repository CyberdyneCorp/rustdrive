import type { Schema } from '$lib/api/generated';
import { jsonBody, requestJson, segment, withQuery } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';
import type { SitesApi } from './SitesApi';
import type { Site, SitePreview, UnpublishedSite } from './types';

/** Sites per page of `GET /v1/sites`: the server's default. */
export const SITE_PAGE_SIZE = 100;

/**
 * SitesApi over the REST API (`/v1/folders/{folderId}/site`, `/v1/sites`). The preview and the
 * publish are the same `POST`: without `confirmationToken` the server answers a preview (200) and
 * publishes nothing; with the preview's token it publishes (201).
 */
export function httpSitesApi(api: ApiFetch): SitesApi {
	const site = (folderId: string) => `/v1/folders/${segment(folderId)}/site`;

	return {
		preview: (folderId, request) => requestJson<SitePreview>(api, site(folderId), jsonBody('POST', request)),
		publish: (folderId, request, confirmationToken) =>
			requestJson<Site>(api, site(folderId), jsonBody('POST', { ...request, confirmationToken })),
		get: (folderId) => requestJson<Site>(api, site(folderId)),
		unpublish: (folderId) => requestJson<UnpublishedSite>(api, site(folderId), { method: 'DELETE' }),
		async list(pageToken) {
			const path = withQuery('/v1/sites', { pageSize: SITE_PAGE_SIZE, pageToken });
			const page = await requestJson<Schema<'SiteList'>>(api, path);
			return { sites: page.sites, nextPageToken: page.nextPageToken ?? undefined };
		}
	};
}
