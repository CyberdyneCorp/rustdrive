import type { Schema } from '$lib/api/generated';
import { jsonBody, requestJson, segment } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';
import type { RetentionApi } from './RetentionApi';

const POLICIES = '/v1/admin/retention/policies';

/** RetentionApi over the REST API. */
export function httpRetentionApi(api: ApiFetch): RetentionApi {
	const policy = (scope: string) => `${POLICIES}/${segment(scope)}`;
	return {
		policies: async () => (await requestJson<Schema<'RetentionPolicyList'>>(api, POLICIES)).policies,
		policy: (scope) => requestJson(api, policy(scope)),
		preview: (scope, rules) => requestJson(api, `${POLICIES}/preview`, jsonBody('POST', { scope, rules })),
		setPolicy: (scope, rules, confirmationToken) =>
			requestJson(api, policy(scope), jsonBody('PUT', { rules, confirmationToken })),
		cancelPending: (scope) => requestJson(api, `${policy(scope)}/pending`, { method: 'DELETE' })
	};
}
