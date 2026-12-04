import type { Schema } from '$lib/api/generated';
import { requestJson, withQuery } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';

export type Change = Schema<'Change'>;
export type ChangeList = Schema<'ChangeList'>;

/** The change feed endpoints. Failures reject with ApiError. */
export interface ChangesApi {
	/** A cursor at the current end of the feed. */
	startCursor(): Promise<string>;
	/** Changes after `cursor`, in commit order. An expired cursor answers 410 `cursor_expired`. */
	listChanges(cursor: string, pageSize?: number): Promise<ChangeList>;
}

export function httpChangesApi(api: ApiFetch): ChangesApi {
	return {
		async startCursor() {
			return (await requestJson<Schema<'StartCursor'>>(api, '/v1/changes/start-cursor')).cursor;
		},
		listChanges: (cursor, pageSize) => requestJson(api, withQuery('/v1/changes', { cursor, pageSize }))
	};
}
