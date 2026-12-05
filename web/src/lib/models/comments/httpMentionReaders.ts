import type { Schema } from '$lib/api/generated';
import { requestJson, segment, withQuery } from '../drive/request';
import { pageOf, type Page } from '../drive/types';
import type { ApiFetch } from '../http/apiFetch';
import type { SharingApi } from '../sharing/SharingApi';

/** Pages read per source; a file shared with more users offers the first ones only. */
export const MAX_READER_PAGES = 10;

/** Who a comment on a file can mention, as far as the caller can tell (see `httpMentionReaders`). */
export interface MentionReaders {
	readersOf(fileId: string, driveId: string): Promise<string[]>;
}

async function allPages<T>(load: (pageToken?: string) => Promise<Page<T>>): Promise<T[]> {
	const items: T[] = [];
	let pageToken: string | undefined;
	for (let page = 0; page < MAX_READER_PAGES; page++) {
		const next = await load(pageToken);
		items.push(...next.items);
		pageToken = next.nextPageToken;
		if (!pageToken) break;
	}
	return items;
}

/** A source that fails offers nobody: the suggestions are a convenience, not a rule. */
const orNobody = (users: Promise<string[]>) => users.catch(() => [] as string[]);

/**
 * The users the API says can read a file: those granted a role on it or on a folder above it
 * (`GET /v1/files/{id}/permissions`, every role includes `read`) and the members of its drive
 * (`GET /v1/drives/{id}/members`). Members of groups and of the organization are not listed by
 * these endpoints, so they are not offered but can still be typed. The server checks every
 * mention again when the comment is posted (422 `invalid_mention`).
 */
export function httpMentionReaders(sharing: Pick<SharingApi, 'listPermissions'>, api: ApiFetch): MentionReaders {
	const granted = async (fileId: string) => {
		const grants = await allPages((pageToken) => sharing.listPermissions(fileId, pageToken));
		return grants.filter((grant) => grant.subject.type === 'user').map((grant) => grant.subject.id);
	};
	const members = async (driveId: string) => {
		const list = await allPages(async (pageToken) => {
			const path = withQuery(`/v1/drives/${segment(driveId)}/members`, { pageToken });
			const page = await requestJson<Schema<'DriveMemberList'>>(api, path);
			return pageOf(page.members, page.nextPageToken);
		});
		return list.map((member) => member.subject);
	};

	return {
		async readersOf(fileId, driveId) {
			const [fromGrants, fromMembers] = await Promise.all([orNobody(granted(fileId)), orNobody(members(driveId))]);
			return [...new Set([...fromGrants, ...fromMembers])].sort();
		}
	};
}
