import type { Schema } from '$lib/api/generated';
import { jsonBody, requestEmpty, requestJson, segment, withQuery } from '../drive/request';
import { pageOf, type Page } from '../drive/types';
import type { ApiFetch } from '../http/apiFetch';

export type ShareLink = Schema<'ShareLink'>;
export type LinkRole = Schema<'LinkRole'>;
export type CreateLink = Schema<'CreateLinkRequest'>;
/** The only answer that carries a link's URL and token. */
export type CreatedShareLink = Schema<'CreatedShareLink'>;

/** Share-link management. Failures reject with ApiError. */
export interface LinksApi {
	/** Newest first. Never carries a token. */
	listLinks(fileId: string, pageToken?: string): Promise<Page<ShareLink>>;
	createLink(fileId: string, request: CreateLink): Promise<CreatedShareLink>;
	revokeLink(linkId: string): Promise<void>;
}

export function httpLinksApi(api: ApiFetch): LinksApi {
	const links = (fileId: string) => `/v1/files/${segment(fileId)}/links`;
	return {
		async listLinks(fileId, pageToken) {
			const list = await requestJson<Schema<'ShareLinkList'>>(api, withQuery(links(fileId), { pageToken }));
			return pageOf(list.links, list.nextPageToken);
		},
		createLink: (fileId, request) => requestJson(api, links(fileId), jsonBody('POST', request)),
		revokeLink: (linkId) => requestEmpty(api, `/v1/links/${segment(linkId)}`, { method: 'DELETE' })
	};
}
