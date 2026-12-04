import { publicApiPath, type FileRequestUpload, type PublicApiClient, type PublicFileRequest, type UploadReceipt } from '$lib/api/public';
import { requestJson, withQuery } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';

/**
 * The two public file-request calls an uploader makes. The same calls go out either with the
 * token alone (an anonymous visitor) or also with the user's bearer token (a request that requires
 * sign-in). Failures reject with ApiError, a network failure with the fetch TypeError.
 */
export interface FileRequestUploads {
	open(token: string): Promise<PublicFileRequest>;
	/** One file's bytes in one request; a failed upload is re-sent whole. */
	upload(token: string, upload: FileRequestUpload, body: Blob): Promise<UploadReceipt>;
}

/** Token only: never sends a user's token. */
export function anonymousUploads(publicApi: PublicApiClient): FileRequestUploads {
	return {
		open: (token) => publicApi.fileRequest(token),
		upload: (token, upload, body) => publicApi.uploadToFileRequest(token, upload, body)
	};
}

/** With the signed-in user's bearer token, for requests that require sign-in. */
export function signedInUploads(api: ApiFetch): FileRequestUploads {
	return {
		open: (token) => requestJson(api, publicApiPath('r', token)),
		upload: (token, upload, body) =>
			requestJson(api, withQuery(publicApiPath('r', token, '/uploads'), { name: upload.name }), {
				method: 'POST',
				headers: { 'Content-Type': 'application/octet-stream' },
				body
			})
	};
}
