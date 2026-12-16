import type { Schema } from '$lib/api/generated';
import { jsonBody, requestJson, segment, withQuery } from '../drive/request';
import { pageOf } from '../drive/types';
import type { ApiFetch } from '../http/apiFetch';
import type { LegalHoldsApi } from './LegalHoldsApi';

const HOLDS = '/v1/admin/legal-holds';

/** LegalHoldsApi over the REST API. */
export function httpLegalHoldsApi(api: ApiFetch): LegalHoldsApi {
	const hold = (holdId: string, action: string) => `${HOLDS}/${segment(holdId)}/${action}`;
	return {
		async holds(state, pageToken) {
			const list = await requestJson<Schema<'LegalHoldList'>>(api, withQuery(HOLDS, { state, pageToken }));
			return pageOf(list.holds, list.nextPageToken);
		},
		async targets(holdId, pageToken) {
			const path = withQuery(hold(holdId, 'targets'), { pageToken });
			const list = await requestJson<Schema<'HeldTargetList'>>(api, path);
			return pageOf(list.targets, list.nextPageToken);
		},
		place: (request) => requestJson(api, HOLDS, jsonBody('POST', request)),
		addTargets: (holdId, targets) => requestJson(api, hold(holdId, 'targets'), jsonBody('POST', { targets })),
		release: (holdId, reason, confirmName) =>
			requestJson(api, hold(holdId, 'release'), jsonBody('POST', { reason, confirmName }))
	};
}
