import { LINK_PASSWORD_HEADER, type PublicApiClient } from '$lib/api/public';
import { segment, withQuery } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';
import { ApiError } from '../problem';

/**
 * One answer of a thumbnail route (docs/api/files.md, "Thumbnails"): the picture, `pending`
 * while the job that makes it runs (202), or `none` for a file without one (404).
 */
export type ThumbnailAnswer = { kind: 'ready'; picture: Blob } | { kind: 'pending' } | { kind: 'none' };

/** Asks for a file's thumbnail. Failures other than 404 reject (ApiError, or the fetch error). */
export interface ThumbnailService {
	fetch(fileId: string, signal: AbortSignal): Promise<ThumbnailAnswer>;
}

/** Thumbnails are JPEGs; the picture is labelled so whatever the response said. */
export const THUMBNAIL_TYPE = 'image/jpeg';

async function answerOf(response: Response): Promise<ThumbnailAnswer> {
	if (response.status === 202) {
		await response.body?.cancel();
		return { kind: 'pending' };
	}
	return { kind: 'ready', picture: new Blob([await response.blob()], { type: THUMBNAIL_TYPE }) };
}

/** A 404 (`no_thumbnail`, or a file gone meanwhile) means "keep the icon"; anything else rejects. */
function noneOnNotFound(error: unknown): ThumbnailAnswer {
	if (error instanceof ApiError && error.status === 404) return { kind: 'none' };
	throw error;
}

/** `GET /v1/files/{fileId}/thumbnail`, with the signed-in user's token. */
export function httpThumbnails(api: ApiFetch): ThumbnailService {
	return {
		fetch: (fileId, signal) => api(`/v1/files/${segment(fileId)}/thumbnail`, { signal }).then(answerOf, noneOnNotFound)
	};
}

/** The share link a public page shows: its token, and its password once one was accepted. */
export interface PublicLinkAccess {
	token(): string;
	password(): string | undefined;
}

/** `GET /v1/s/{token}/thumbnail?nodeId=`, without a session; never counted as a download. */
export function publicThumbnails(request: PublicApiClient['request'], link: PublicLinkAccess): ThumbnailService {
	return {
		fetch: (nodeId, signal) => {
			const password = link.password();
			const headers: Record<string, string> = password === undefined ? {} : { [LINK_PASSWORD_HEADER]: password };
			return request('s', link.token(), withQuery('/thumbnail', { nodeId }), { headers, signal }).then(answerOf, noneOnNotFound);
		}
	};
}
