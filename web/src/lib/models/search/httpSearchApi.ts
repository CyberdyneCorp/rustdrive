import type { ApiFetch } from '../http/apiFetch';
import { notWired } from '../notWired';
import type { SearchApi } from './SearchApi';

/** SearchApi over the REST API. Not mapped yet (W3-WEB-SEARCH): every call rejects. */
export function httpSearchApi(_api: ApiFetch): SearchApi {
	const fail = notWired('search');
	return {
		search: fail,
		filterFields: fail
	};
}
