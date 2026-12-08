import { requestJson, withQuery } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';
import type { CreditsApi } from './CreditsApi';
import type { Credits } from './types';

/** CreditsApi over the REST API (`GET /v1/admin/credits`). */
export function httpCreditsApi(api: ApiFetch): CreditsApi {
	return {
		get: (pageToken) => requestJson<Credits>(api, withQuery('/v1/admin/credits', { pageToken }))
	};
}
