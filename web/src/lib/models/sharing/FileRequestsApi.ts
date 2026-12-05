import type { Schema } from '$lib/api/generated';
import { jsonBody, requestEmpty, requestJson, segment, withQuery } from '../drive/request';
import { pageOf, type Page } from '../drive/types';
import type { ApiFetch } from '../http/apiFetch';

export type FileRequest = Schema<'FileRequest'>;
export type CreateFileRequest = Schema<'CreateFileRequestRequest'>;
export type FileRequestPatch = Schema<'UpdateFileRequestRequest'>;
/** The only answer that carries a request's URL and token. */
export type CreatedFileRequest = Schema<'CreatedFileRequest'>;

/** File-request management on a folder. Failures reject with ApiError. */
export interface FileRequestsApi {
	/** Newest first. Never carries a token. */
	listFileRequests(folderId: string, pageToken?: string): Promise<Page<FileRequest>>;
	createFileRequest(folderId: string, request: CreateFileRequest): Promise<CreatedFileRequest>;
	/** Change settings, or close with `closed: true` (its link then answers 410). */
	updateFileRequest(requestId: string, patch: FileRequestPatch): Promise<FileRequest>;
	/** Files already uploaded stay in the folder. */
	deleteFileRequest(requestId: string): Promise<void>;
}

export function httpFileRequestsApi(api: ApiFetch): FileRequestsApi {
	const requests = (folderId: string) => `/v1/folders/${segment(folderId)}/requests`;
	const request = (requestId: string) => `/v1/requests/${segment(requestId)}`;
	return {
		async listFileRequests(folderId, pageToken) {
			const list = await requestJson<Schema<'FileRequestList'>>(api, withQuery(requests(folderId), { pageToken }));
			return pageOf(list.requests, list.nextPageToken);
		},
		createFileRequest: (folderId, body) => requestJson(api, requests(folderId), jsonBody('POST', body)),
		updateFileRequest: (requestId, patch) => requestJson(api, request(requestId), jsonBody('PATCH', patch)),
		deleteFileRequest: (requestId) => requestEmpty(api, request(requestId), { method: 'DELETE' })
	};
}
