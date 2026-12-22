import type { Schema } from '$lib/api/generated';
import type { ApiFetch } from '../http/apiFetch';
import { jsonBody, requestEmpty, requestJson, segment, withQuery } from './request';
import {
	labelsField,
	pageOf,
	type CopyTarget,
	type Drive,
	type DriveFile,
	type EmptiedTrash,
	type FilePatch,
	type ListOptions,
	type Page
} from './types';

/** The drive and file-tree endpoints the browser uses. Failures reject with ApiError. */
export interface DriveApi {
	listDrives(pageToken?: string): Promise<Page<Drive>>;
	getDrive(driveId: string): Promise<Drive>;
	getFile(fileId: string): Promise<DriveFile>;
	listChildren(parentId: string, options?: ListOptions): Promise<Page<DriveFile>>;
	listTrash(driveId: string, pageToken?: string): Promise<Page<DriveFile>>;
	createFolder(parentId: string, name: string): Promise<DriveFile>;
	/** Rename, move (`parentId`), star. */
	updateFile(fileId: string, patch: FilePatch): Promise<DriveFile>;
	copyFile(fileId: string, target: CopyTarget): Promise<DriveFile>;
	trashFile(fileId: string): Promise<DriveFile>;
	restoreFile(fileId: string): Promise<DriveFile>;
	/** Permanent delete; needs manage access to the drive. */
	deleteFile(fileId: string): Promise<void>;
	/** Deletes the trash for good; what the organization's retention rules keep stays and is counted. */
	emptyTrash(driveId: string): Promise<EmptiedTrash>;
}

type FileList = Schema<'FileList'>;

/** DriveApi over the Rustdrive REST API. */
export function httpDriveApi(api: ApiFetch): DriveApi {
	const file = (fileId: string, action = '') => `/v1/files/${segment(fileId)}${action}`;
	const files = async (path: string) => {
		const list = await requestJson<FileList>(api, path);
		return pageOf(list.files, list.nextPageToken);
	};

	return {
		async listDrives(pageToken) {
			const list = await requestJson<Schema<'DriveList'>>(api, withQuery('/v1/drives', { pageToken }));
			return pageOf(list.drives, list.nextPageToken);
		},
		getDrive: (driveId) => requestJson(api, `/v1/drives/${segment(driveId)}`),
		// `canDescribe` and `starred` are not part of the ETag: a copy revalidated by the browser's
		// HTTP cache (304) would keep their old values, so the file is always read in full.
		getFile: (fileId) => requestJson(api, file(fileId), { cache: 'no-store' }),
		listChildren: (parentId, { withLabels, ...options } = {}) =>
			files(withQuery('/v1/files', { parentId, ...options, fields: labelsField(withLabels) })),
		listTrash: (driveId, pageToken) => files(withQuery('/v1/trash', { driveId, pageToken })),
		createFolder: (parentId, name) =>
			requestJson(api, '/v1/files', jsonBody('POST', { kind: 'folder', parentId, name })),
		updateFile: (fileId, patch) => requestJson(api, file(fileId), jsonBody('PATCH', patch)),
		copyFile: (fileId, target) => requestJson(api, file(fileId, '/copy'), jsonBody('POST', target)),
		trashFile: (fileId) => requestJson(api, file(fileId, '/trash'), { method: 'POST' }),
		restoreFile: (fileId) => requestJson(api, file(fileId, '/restore'), { method: 'POST' }),
		deleteFile: (fileId) => requestEmpty(api, file(fileId), { method: 'DELETE' }),
		emptyTrash: (driveId) => requestJson(api, withQuery('/v1/trash', { driveId }), { method: 'DELETE' })
	};
}
