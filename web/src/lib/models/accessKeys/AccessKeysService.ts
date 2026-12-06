import type { Schema } from '$lib/api/generated';
import { jsonBody, requestEmpty, requestJson, segment, withQuery } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';
import type { AccessKey, Caller, CreatedAccessKey, NewAccessKey } from './types';

/** The largest page `GET /v1/access-keys` serves. */
export const ACCESS_KEY_PAGE_SIZE = 1000;

/**
 * The caller's own S3 access keys and WebDAV app passwords (access-keys spec). Failures reject
 * with ApiError: 400 for an invalid label, kind or root that is not a live folder, 403 for a
 * guest or a token without `rustdrive:write`, 404 for a root the caller cannot read and for a
 * credential that is not theirs.
 */
export interface AccessKeysService {
	/** Every credential of the caller, newest first, without secrets. */
	list(): Promise<AccessKey[]>;
	/** Creates a credential; the answer holds its secret, which no later call returns. */
	create(request: NewAccessKey): Promise<CreatedAccessKey>;
	/** Revokes a credential: its next request is refused on every node. */
	revoke(keyId: string): Promise<void>;
	/** Who the API sees (`GET /v1/me`), for hiding actions the caller's roles do not allow. */
	caller(): Promise<Caller>;
}

/** AccessKeysService over the REST API (`/v1/access-keys`, `/v1/me`). */
export function httpAccessKeysService(api: ApiFetch): AccessKeysService {
	return {
		async list() {
			const keys: AccessKey[] = [];
			let pageToken: string | undefined;
			do {
				const path = withQuery('/v1/access-keys', { pageSize: ACCESS_KEY_PAGE_SIZE, pageToken });
				const page = await requestJson<Schema<'AccessKeyList'>>(api, path);
				keys.push(...page.keys);
				pageToken = page.nextPageToken ?? undefined;
			} while (pageToken);
			return keys;
		},
		create: (request) => requestJson(api, '/v1/access-keys', jsonBody('POST', request)),
		revoke: (keyId) => requestEmpty(api, `/v1/access-keys/${segment(keyId)}`, { method: 'DELETE' }),
		caller: () => requestJson(api, '/v1/me')
	};
}
