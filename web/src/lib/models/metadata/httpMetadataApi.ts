import type { ApiFetch } from '../http/apiFetch';
import { notWired } from '../notWired';
import type { MetadataApi } from './MetadataApi';

/** MetadataApi over the REST API. Not mapped yet (W3-WEB-METADATA): every call rejects. */
export function httpMetadataApi(_api: ApiFetch): MetadataApi {
	const fail = notWired('metadata');
	return {
		listDocuments: fail,
		getDocument: fail,
		putDocument: fail,
		patchDocument: fail,
		deleteDocument: fail,
		listSchemas: fail,
		registerSchema: fail
	};
}
