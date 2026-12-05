import type { Schema } from '$lib/api/generated';
import { jsonBody, requestEmpty, requestJson, segment, withQuery } from '../drive/request';
import { pageOf, type Page } from '../drive/types';
import type { ApiFetch } from '../http/apiFetch';

export type Permission = Schema<'Permission'>;
export type ShareRole = Schema<'ShareRole'>;
export type Subject = Schema<'Subject'>;
export type SubjectType = Schema<'SubjectType'>;
export type SharedItem = Schema<'SharedItem'>;
export type TransferOwnership = Schema<'TransferOwnershipRequest'>;

/** One page of `GET /v1/shared-with-me`, plus whether group and org shares were cut short. */
export interface SharedWithMePage extends Page<SharedItem> {
	truncated: boolean;
}

/** Grants on nodes and the caller's shared-with-me list. Failures reject with ApiError. */
export interface SharingApi {
	/** Direct grants first, then inherited ones from the nearest ancestor up. */
	listPermissions(fileId: string, pageToken?: string): Promise<Page<Permission>>;
	/** In force when it resolves; 503 when the authorization service did not confirm it. */
	grant(fileId: string, subject: Subject, role: ShareRole): Promise<Permission>;
	/** 409 `last_owner` for the only owner; 409 `conflict` for an inherited grant. */
	changeRole(fileId: string, permissionId: string, role: ShareRole): Promise<Permission>;
	revoke(fileId: string, permissionId: string): Promise<void>;
	/** Resolves to the new owner's grant. */
	transferOwnership(fileId: string, request: TransferOwnership): Promise<Permission>;
	listSharedWithMe(pageToken?: string): Promise<SharedWithMePage>;
}

export function httpSharingApi(api: ApiFetch): SharingApi {
	const permissions = (fileId: string) => `/v1/files/${segment(fileId)}/permissions`;
	const permission = (fileId: string, permissionId: string) => `${permissions(fileId)}/${segment(permissionId)}`;

	return {
		async listPermissions(fileId, pageToken) {
			const list = await requestJson<Schema<'PermissionList'>>(api, withQuery(permissions(fileId), { pageToken }));
			return pageOf(list.permissions, list.nextPageToken);
		},
		grant: (fileId, subject, role) => requestJson(api, permissions(fileId), jsonBody('POST', { subject, role })),
		changeRole: (fileId, permissionId, role) =>
			requestJson(api, permission(fileId, permissionId), jsonBody('PATCH', { role })),
		revoke: (fileId, permissionId) => requestEmpty(api, permission(fileId, permissionId), { method: 'DELETE' }),
		transferOwnership: (fileId, request) =>
			requestJson(api, `/v1/files/${segment(fileId)}/transfer-ownership`, jsonBody('POST', request)),
		async listSharedWithMe(pageToken) {
			const list = await requestJson<Schema<'SharedWithMeList'>>(api, withQuery('/v1/shared-with-me', { pageToken }));
			return { ...pageOf(list.items, list.nextPageToken), truncated: list.truncated };
		}
	};
}
