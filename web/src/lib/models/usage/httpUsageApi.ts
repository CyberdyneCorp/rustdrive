import { jsonBody, requestEmpty, requestJson, segment, withQuery } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';
import type { UsageApi } from './UsageApi';
import type { UsageSnapshot } from './types';

/** UsageApi over the REST API. */
export function httpUsageApi(api: ApiFetch): UsageApi {
	const cap = (subject: string) => `/v1/admin/usage/users/${segment(subject)}/cap`;
	return {
		usage: () => requestJson(api, '/v1/usage'),
		adminUsage: () => requestJson(api, '/v1/admin/usage'),
		users: (query = {}) => requestJson(api, withQuery('/v1/admin/usage/users', { ...query })),
		setCap: (subject, capBytes) => requestJson(api, cap(subject), jsonBody('PUT', { capBytes })),
		clearCap: (subject) => requestEmpty(api, cap(subject), { method: 'DELETE' }),
		refreshPlan: () => requestEmpty(api, '/v1/admin/usage/refresh-plan', { method: 'POST' }),
		async snapshots(from, to) {
			const path = withQuery('/v1/admin/usage/snapshots', { from, to });
			return (await requestJson<{ snapshots: UsageSnapshot[] }>(api, path)).snapshots;
		}
	};
}
