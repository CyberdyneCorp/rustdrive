import { jsonBody, requestJson, segment } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';
import type { StorageApi } from './StorageApi';
import type { ArchiveEstimate, ArweaveArchive, FileStorage, IpfsPin } from './types';

/**
 * StorageApi over the REST API: `GET /v1/files/{fileId}/storage`, `POST`/`DELETE
 * /v1/files/{fileId}/ipfs/pin` and `POST /v1/files/{fileId}/arweave`, which answers an estimate
 * without a confirmation token and starts the archive with one.
 */
export function httpStorageApi(api: ApiFetch): StorageApi {
	const file = (fileId: string) => `/v1/files/${segment(fileId)}`;

	return {
		storage: (fileId) => requestJson<FileStorage>(api, `${file(fileId)}/storage`),
		pin: (fileId) => requestJson<IpfsPin>(api, `${file(fileId)}/ipfs/pin`, { method: 'POST' }),
		unpin: (fileId) => requestJson<IpfsPin>(api, `${file(fileId)}/ipfs/pin`, { method: 'DELETE' }),
		estimate: (fileId, mode) => requestJson<ArchiveEstimate>(api, `${file(fileId)}/arweave`, jsonBody('POST', { mode })),
		archive: (fileId, mode, confirmationToken) =>
			requestJson<ArweaveArchive>(api, `${file(fileId)}/arweave`, jsonBody('POST', { mode, confirmationToken }))
	};
}
