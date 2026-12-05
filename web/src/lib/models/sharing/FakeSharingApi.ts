import type { DriveFile, Page } from '../drive/types';
import { ApiError } from '../problem';
import type { Permission, SharedItem, SharedWithMePage, SharingApi, ShareRole, Subject, TransferOwnership } from './SharingApi';
import { roleAllowed } from './roles';

const AT = '2026-12-01T10:00:00Z';

function problem(status: number, code: string, title: string, detail?: string): ApiError {
	return new ApiError({ status, code, title, detail });
}

const sameSubject = (a: Subject, b: Subject) => a.type === b.type && a.id === b.id;

/**
 * In-memory grants with the server's rules: inherited grants cannot be changed here (409
 * `conflict`), the last owner cannot be revoked or downgraded (409 `last_owner`), and a role a
 * subject cannot hold is refused (422 `invalid_role_for_subject`).
 */
export class FakeSharingApi implements SharingApi {
	/** Grants per node, direct ones first, as `listPermissions` returns them. */
	readonly permissions = new Map<string, Permission[]>();
	readonly shared: SharedItem[] = [];
	readonly calls: string[] = [];
	/** Makes the next call to `method` fail with `error`. */
	readonly failNext = new Map<string, unknown>();
	pageSize = 100;
	truncated = false;
	#next = 1;

	/** Adds a grant; with `inheritedFrom`, one the node inherits from that folder. */
	addGrant(fileId: string, subject: Subject, role: ShareRole, inheritedFrom?: string): Permission {
		const grant: Permission = { id: `perm-${this.#next++}`, subject, role, grantedAt: AT, grantedBy: 'ada', inheritedFrom };
		const list = this.permissions.get(fileId) ?? [];
		this.permissions.set(fileId, inheritedFrom ? [...list, grant] : [grant, ...list]);
		return grant;
	}

	/** Puts a node at the top of the caller's shared-with-me list. */
	share(file: DriveFile, role: ShareRole = 'viewer', sharedBy = 'grace'): SharedItem {
		const item: SharedItem = { file, role, sharedAt: AT, sharedBy, via: 'user' };
		this.shared.unshift(item);
		return item;
	}

	unshare(fileId: string): void {
		const index = this.shared.findIndex((item) => item.file.id === fileId);
		if (index >= 0) this.shared.splice(index, 1);
	}

	async listPermissions(fileId: string, pageToken?: string): Promise<Page<Permission>> {
		this.#enter('listPermissions', fileId);
		return this.#page(this.#list(fileId), pageToken);
	}

	async grant(fileId: string, subject: Subject, role: ShareRole): Promise<Permission> {
		this.#enter('grant', `${fileId}:${subject.type}:${subject.id}:${role}`);
		if (!roleAllowed(subject.type, role)) {
			throw problem(422, 'invalid_role_for_subject', 'That role cannot be given to this kind of subject.');
		}
		const existing = this.#list(fileId).find((p) => !p.inheritedFrom && sameSubject(p.subject, subject));
		if (existing) return this.#replace(fileId, { ...existing, role });
		return this.addGrant(fileId, subject, role);
	}

	async changeRole(fileId: string, permissionId: string, role: ShareRole): Promise<Permission> {
		this.#enter('changeRole', `${fileId}:${permissionId}:${role}`);
		const grant = this.#direct(fileId, permissionId);
		if (grant.role === 'owner' && role !== 'owner') this.#assertNotLastOwner(fileId);
		return this.#replace(fileId, { ...grant, role });
	}

	async revoke(fileId: string, permissionId: string): Promise<void> {
		this.#enter('revoke', `${fileId}:${permissionId}`);
		const grant = this.#direct(fileId, permissionId);
		if (grant.role === 'owner') this.#assertNotLastOwner(fileId);
		this.permissions.set(fileId, this.#list(fileId).filter((p) => p.id !== permissionId));
	}

	async transferOwnership(fileId: string, request: TransferOwnership): Promise<Permission> {
		this.#enter('transferOwnership', `${fileId}:${request.newOwner}`);
		const previous = this.#list(fileId).find((p) => !p.inheritedFrom && p.role === 'owner');
		if (previous) this.#replace(fileId, { ...previous, role: request.previousOwnerRole ?? 'editor' });
		return this.grant(fileId, { type: 'user', id: request.newOwner }, 'owner');
	}

	async listSharedWithMe(pageToken?: string): Promise<SharedWithMePage> {
		this.#enter('listSharedWithMe', pageToken);
		return { ...this.#page(this.shared, pageToken), truncated: this.truncated };
	}

	#enter(method: string, arg = ''): void {
		this.calls.push(`${method}:${arg}`);
		const failure = this.failNext.get(method);
		if (failure === undefined) return;
		this.failNext.delete(method);
		throw failure;
	}

	#page<T>(all: T[], pageToken?: string): Page<T> {
		const start = pageToken ? Number(pageToken) : 0;
		const end = start + this.pageSize;
		const items = all.slice(start, end);
		return end < all.length ? { items, nextPageToken: String(end) } : { items };
	}

	#list(fileId: string): Permission[] {
		return this.permissions.get(fileId) ?? [];
	}

	#direct(fileId: string, permissionId: string): Permission {
		const grant = this.#list(fileId).find((p) => p.id === permissionId);
		if (!grant) throw problem(404, 'not_found', 'Not found.');
		if (grant.inheritedFrom) {
			throw problem(409, 'conflict', 'This grant is inherited.', `Change it on folder ${grant.inheritedFrom}.`);
		}
		return grant;
	}

	#assertNotLastOwner(fileId: string): void {
		const owners = this.#list(fileId).filter((p) => !p.inheritedFrom && p.role === 'owner');
		if (owners.length <= 1) {
			throw problem(409, 'last_owner', 'A file must keep an owner.', 'Transfer ownership before you remove the last owner.');
		}
	}

	#replace(fileId: string, grant: Permission): Permission {
		this.permissions.set(fileId, this.#list(fileId).map((p) => (p.id === grant.id ? grant : p)));
		return grant;
	}
}
