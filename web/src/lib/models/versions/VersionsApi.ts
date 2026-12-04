import type { Schema } from '$lib/api/generated';
import { jsonBody, requestEmpty, requestJson, segment, withQuery } from '../drive/request';
import { pageOf, type Page } from '../drive/types';
import type { ApiFetch } from '../http/apiFetch';

export type Version = Schema<'Version'>;
export type VersionPatch = Schema<'UpdateVersionRequest'>;

/** A file's version history. Failures reject with ApiError. */
export interface VersionsApi {
	/** Newest first. */
	listVersions(fileId: string, pageToken?: string): Promise<Page<Version>>;
	/** Label it (an empty label clears it) or set keep-forever. */
	updateVersion(fileId: string, versionId: string, patch: VersionPatch): Promise<Version>;
	/** Makes a copy of the version the file's new current version. */
	restoreVersion(fileId: string, versionId: string): Promise<Version>;
	/** The current version cannot be deleted (409). */
	deleteVersion(fileId: string, versionId: string): Promise<void>;
}

export function httpVersionsApi(api: ApiFetch): VersionsApi {
	const versions = (fileId: string) => `/v1/files/${segment(fileId)}/versions`;
	const version = (fileId: string, versionId: string, action = '') =>
		`${versions(fileId)}/${segment(versionId)}${action}`;

	return {
		async listVersions(fileId, pageToken) {
			const list = await requestJson<Schema<'VersionList'>>(api, withQuery(versions(fileId), { pageToken }));
			return pageOf(list.versions, list.nextPageToken);
		},
		updateVersion: (fileId, versionId, patch) =>
			requestJson(api, version(fileId, versionId), jsonBody('PATCH', patch)),
		restoreVersion: (fileId, versionId) =>
			requestJson(api, version(fileId, versionId, '/restore'), { method: 'POST' }),
		deleteVersion: (fileId, versionId) => requestEmpty(api, version(fileId, versionId), { method: 'DELETE' })
	};
}
