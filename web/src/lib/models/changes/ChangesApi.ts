import type { Schema } from '$lib/api/generated';
import { requestJson, withQuery } from '../drive/request';
import type { ApiFetch, ConsistencyToken } from '../http/apiFetch';

export type Change = Schema<'Change'>;
export type ChangeList = Schema<'ChangeList'>;

/** The change feed endpoints. Failures reject with ApiError. */
export interface ChangesApi {
	/** A cursor at the current end of the feed. */
	startCursor(): Promise<string>;
	/** Changes after `cursor`, in commit order. An expired cursor answers 410 `cursor_expired`. */
	listChanges(cursor: string, pageSize?: number): Promise<ChangeList>;
	/**
	 * Opens the live stream of changes after `cursor` (`text/event-stream`, one `Change` per
	 * message, each `id` the cursor after it); aborting `signal` closes it. An expired cursor
	 * rejects with 410 `cursor_expired` before the stream opens. Without it the feed only polls.
	 */
	watch?(cursor: string, signal: AbortSignal): Promise<ReadableStream<Uint8Array>>;
	/**
	 * Keeps a consistency token the stream sent, so the requests that follow (a listing reloaded
	 * because of a change) read at least as far as the change (docs/api/conventions.md).
	 */
	observeConsistency?(token: string): void;
}

/** `consistency` is the token `api` echoes; the stream's tokens go to it. */
export function httpChangesApi(api: ApiFetch, consistency?: ConsistencyToken): ChangesApi {
	return {
		observeConsistency: (token) => consistency?.offer(token),
		async startCursor() {
			return (await requestJson<Schema<'StartCursor'>>(api, '/v1/changes/start-cursor')).cursor;
		},
		listChanges: (cursor, pageSize) => requestJson(api, withQuery('/v1/changes', { cursor, pageSize })),
		async watch(cursor, signal) {
			// `Last-Event-ID` carries the cursor, as a browser's EventSource would on reconnecting.
			const response = await api('/v1/changes/watch', {
				headers: { Accept: 'text/event-stream', 'Last-Event-ID': cursor },
				cache: 'no-store',
				signal
			});
			// A proxy or an HTML fallback may answer 200 with something else: that is no stream.
			const type = response.headers.get('content-type') ?? '';
			if (!type.startsWith('text/event-stream')) throw new TypeError(`the change stream answered ${type || 'without a type'}`);
			if (!response.body) throw new TypeError('the change stream answered without a body');
			return response.body;
		}
	};
}
