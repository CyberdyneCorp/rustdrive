import type { Schema } from '$lib/api/generated';
import type { DriveApi } from '$lib/models/drive/DriveApi';
import type { DriveFile } from '$lib/models/drive/types';
import { ApiError } from '$lib/models/problem';
import { roleAllowed } from '$lib/models/sharing/roles';
import type { Permission, SharingApi, ShareRole, Subject } from '$lib/models/sharing/SharingApi';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { conflictMessage } from './shareSupport';

export interface ShareDialogDeps {
	sharing: SharingApi;
	/** Names the node and the folders inherited grants come from. */
	files: Pick<DriveApi, 'getFile'>;
	/** The signed-in user's subject: holding `owner` on the node lets them manage it. */
	me: string | null;
	/** The caller's access to the node's drive: `manage` lets them manage every node in it. */
	driveAccess?: Schema<'Access'>;
	/**
	 * Called once, the first time a load shows that the caller manages the node (on a retry or a
	 * later page too): the dialog's link manager loads the node's links then.
	 */
	onManageable?: (fileId: string) => Promise<void>;
	timers?: Timers;
}

const sameSubject = (a: Subject, b: Subject) => a.type === b.type && a.id === b.id;

/**
 * The share dialog of one file or folder: its direct grants and the grants it inherits (each with
 * the folder it comes from); for a manager, grant, change role, revoke and transfer ownership.
 * A 409 (the last owner, an inherited grant) is shown as `conflict` with the server's explanation,
 * and the list keeps its grants.
 */
export class ShareDialogVM {
	file = $state<DriveFile | null>(null);
	permissions = $state<Permission[]>([]);
	nextPageToken = $state<string | undefined>(undefined);
	/** Names of the folders inherited grants come from, by folder ID. */
	sources = $state<Record<string, string>>({});
	notFound = $state(false);
	/** The explanation of the last 409, until the next command. */
	conflict = $state<string | null>(null);
	readonly errors: ErrorPresenterVM;
	readonly #deps: ShareDialogDeps;
	#announced = false;

	constructor(deps: ShareDialogDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	get direct(): Permission[] {
		return this.permissions.filter((p) => !p.inheritedFrom);
	}

	get inherited(): Permission[] {
		return this.permissions.filter((p) => !!p.inheritedFrom);
	}

	/**
	 * Managers see the controls; everyone else gets a read-only list. The server decides anyway.
	 * Without drive `manage`, this looks for the caller's owner grant in the pages loaded so far: an
	 * owner whose grant is on a later page gets the controls once that page is loaded.
	 */
	get canManage(): boolean {
		if (this.#deps.driveAccess === 'manage') return true;
		const me = this.#deps.me;
		return me !== null && this.permissions.some((p) => p.role === 'owner' && sameSubject(p.subject, { type: 'user', id: me }));
	}

	async open(fileId: string): Promise<void> {
		this.conflict = null;
		await this.errors.run(async () => {
			try {
				const [file, page] = await Promise.all([this.#deps.files.getFile(fileId), this.#deps.sharing.listPermissions(fileId)]);
				this.file = file;
				this.permissions = page.items;
				this.nextPageToken = page.nextPageToken;
				this.notFound = false;
			} catch (error) {
				if (!(error instanceof ApiError && error.status === 404)) throw error;
				this.notFound = true;
				this.permissions = [];
			}
			// Inside the action, so a retry from the error panel also names sources and loads links.
			await this.#afterLoad();
		});
	}

	async loadMore(): Promise<void> {
		const file = this.file;
		const pageToken = this.nextPageToken;
		if (!file || !pageToken) return;
		await this.errors.run(async () => {
			const page = await this.#deps.sharing.listPermissions(file.id, pageToken);
			this.permissions = [...this.permissions, ...page.items];
			this.nextPageToken = page.nextPageToken;
			await this.#afterLoad();
		});
	}

	/** The folder an inherited grant comes from, by name when the caller can read it. */
	sourceName(permission: Permission): string | null {
		const source = permission.inheritedFrom;
		if (!source) return null;
		return this.sources[source] ?? 'a parent folder';
	}

	/** Grants `role` to `subject`; resolves to whether it was granted. */
	grant(subject: Subject, role: ShareRole): Promise<boolean> {
		const file = this.file;
		const id = subject.id.trim();
		if (!file || id === '' || !roleAllowed(subject.type, role)) return Promise.resolve(false);
		return this.#mutate(async () => {
			const granted = await this.#deps.sharing.grant(file.id, { type: subject.type, id }, role);
			// Granting to a subject that already has a direct grant changes that grant (same ID).
			this.permissions = [granted, ...this.permissions.filter((p) => p.id !== granted.id)];
		});
	}

	async changeRole(permission: Permission, role: ShareRole): Promise<void> {
		const file = this.file;
		if (!file || permission.role === role) return;
		await this.#mutate(async () => {
			const changed = await this.#deps.sharing.changeRole(file.id, permission.id, role);
			this.permissions = this.permissions.map((p) => (p.id === changed.id ? changed : p));
		});
	}

	async revoke(permission: Permission): Promise<void> {
		const file = this.file;
		if (!file) return;
		await this.#mutate(async () => {
			await this.#deps.sharing.revoke(file.id, permission.id);
			this.permissions = this.permissions.filter((p) => p.id !== permission.id);
		});
	}

	/**
	 * Makes `newOwner` the owner; the caller keeps `previousOwnerRole`. Then reloads the grants as a
	 * command of its own, so a retry after a failed reload never sends the transfer again.
	 */
	async transferOwnership(newOwner: string, previousOwnerRole: ShareRole = 'editor'): Promise<boolean> {
		const file = this.file;
		const owner = newOwner.trim();
		if (!file || owner === '') return false;
		const done = await this.#mutate(async () => {
			await this.#deps.sharing.transferOwnership(file.id, { newOwner: owner, previousOwnerRole });
		});
		if (done) await this.open(file.id);
		return done;
	}

	dismissConflict(): void {
		this.conflict = null;
	}

	/**
	 * Runs a change and its state update together, so a retry from the error panel also updates the
	 * screen. A 409 becomes `conflict` instead of an error panel. Resolves to whether it succeeded.
	 */
	async #mutate(change: () => Promise<void>): Promise<boolean> {
		this.conflict = null;
		const done = await this.errors.run(async () => {
			try {
				await change();
				return true;
			} catch (error) {
				const message = conflictMessage(error);
				if (message === null) throw error;
				this.conflict = message;
				return false;
			}
		});
		return done === true;
	}

	async #afterLoad(): Promise<void> {
		await this.#nameSources();
		const file = this.file;
		if (this.#announced || !file || !this.canManage) return;
		this.#announced = true;
		await this.#deps.onManageable?.(file.id);
	}

	/** Looks up the names of source folders not named yet; one the caller cannot read stays unnamed. */
	async #nameSources(): Promise<void> {
		const all = this.inherited.map((p) => p.inheritedFrom!).filter((id) => !(id in this.sources));
		const ids = all.filter((id, index) => all.indexOf(id) === index);
		const names = await Promise.all(
			ids.map(async (id) => [id, await this.#deps.files.getFile(id).then((f) => f.name, () => null)] as const)
		);
		const found = names.filter((entry): entry is readonly [string, string] => entry[1] !== null);
		if (found.length > 0) this.sources = { ...this.sources, ...Object.fromEntries(found) };
	}
}
