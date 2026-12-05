import type { AccessKeysService } from '$lib/models/accessKeys/AccessKeysService';
import { connectionUrl, type AccessEndpoints } from '$lib/models/accessKeys/endpoints';
import { isAccessKeyLabel, isGuestOnly, MAX_LABEL_LENGTH, type AccessKey, type AccessKeyKind, type NewAccessKey } from '$lib/models/accessKeys/types';
import { ApiError } from '$lib/models/problem';
import { expiresAfterDays } from '$lib/models/sharing/expiry';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import type { Clipboard } from '../share/shareSupport';
import { RootFolderPickerVM, type PickedFolder, type PickerDriveApi } from './RootFolderPickerVM.svelte';

/** The create form. An empty expiry is `null` (never expires); no root reaches every drive. */
export interface AccessKeyDraft {
	kind: AccessKeyKind;
	label: string;
	readOnly: boolean;
	root: PickedFolder | null;
	expiresInDays: number | null;
}

export const EMPTY_ACCESS_KEY_DRAFT: Readonly<AccessKeyDraft> = { kind: 's3', label: '', readOnly: false, root: null, expiresInDays: null };

/** A just-created credential: the only time its secret is known. */
export interface CreatedCredential {
	key: AccessKey;
	secret: string;
	/** The S3 endpoint or WebDAV mount URL, when the deployment publishes it. */
	connectionUrl: string | null;
}

/** The form's expiry: a number input that was cleared reads as empty, not as 0. */
function expiryDays(value: number | null | undefined): number | null {
	return value === undefined || value === null || Number.isNaN(value) ? null : value;
}

/** Why the draft cannot be sent, or null. */
export function accessKeyDraftProblem(draft: AccessKeyDraft): string | null {
	if (!isAccessKeyLabel(draft.label.trim())) return `Give it a label of 1 to ${MAX_LABEL_LENGTH} characters.`;
	const days = expiryDays(draft.expiresInDays);
	if (days !== null && !(Number.isInteger(days) && days > 0)) return 'Expiry must be a whole number of days, 1 or more.';
	return null;
}

function ignoreNotFound(error: unknown): void {
	if (!(error instanceof ApiError && error.status === 404)) throw error;
}

export interface AccessKeysDeps {
	service: AccessKeysService;
	/** Names the root folders of listed keys, and feeds the root-folder picker. */
	files: PickerDriveApi;
	clipboard: Clipboard;
	endpoints: AccessEndpoints;
	now?: () => number;
	timers?: Timers;
}

/**
 * Settings → Access keys (D-4a.5): the caller's S3 keys and WebDAV app passwords, the create
 * dialog with its one-time secret, and revocation after a confirmation. The secret lives only in
 * `created`, which closing the dialog clears; nothing else keeps it, and no later call returns it.
 * A create that resolves after its dialog was closed (or reopened) drops the secret unseen.
 * Create actions are hidden from guests; the API still answers a direct attempt with 403.
 */
export class AccessKeysVM {
	keys = $state<AccessKey[]>([]);
	loaded = $state(false);
	/** False for guests, and until the caller's roles are known. */
	canCreate = $state(false);
	dialogOpen = $state(false);
	draft = $state<AccessKeyDraft>({ ...EMPTY_ACCESS_KEY_DRAFT });
	formError = $state<string | null>(null);
	/** The root-folder picker while it is open. */
	picker = $state<RootFolderPickerVM | null>(null);
	created = $state<CreatedCredential | null>(null);
	copied = $state(false);
	/** The credential whose revocation awaits confirmation. */
	confirming = $state<AccessKey | null>(null);
	/** Root folder names by ID; null when the folder can no longer be opened. */
	rootNames = $state<Record<string, string | null>>({});
	readonly errors: ErrorPresenterVM;
	readonly #deps: AccessKeysDeps;
	/** Bumped whenever the dialog opens or closes, so a late create knows its dialog is gone. */
	#dialogGeneration = 0;

	constructor(deps: AccessKeysDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	/**
	 * Loads the list and the caller independently: a failing caller lookup keeps create hidden but
	 * still shows (and lets the user revoke) the credentials; either failure is reported.
	 */
	async open(): Promise<void> {
		let listed = false;
		await this.errors.run(async () => {
			const [caller, keys] = await Promise.allSettled([this.#deps.service.caller(), this.#deps.service.list()]);
			this.canCreate = caller.status === 'fulfilled' && !isGuestOnly(caller.value);
			if (keys.status === 'fulfilled') {
				this.keys = keys.value;
				this.loaded = listed = true;
			}
			const failed = [keys, caller].find((result) => result.status === 'rejected');
			if (failed) throw failed.reason;
		});
		if (listed) await this.#nameRoots();
	}

	openCreate(): void {
		this.#resetDialog();
		this.dialogOpen = true;
	}

	/** Closes the dialog and forgets the new secret for good. */
	closeCreate(): void {
		this.#resetDialog();
		this.dialogOpen = false;
	}

	/** Creates a credential from the draft; resolves to whether it was created. */
	async create(): Promise<boolean> {
		const draft = this.draft;
		this.formError = accessKeyDraftProblem(draft);
		if (this.formError) return false;
		const request = this.#request(draft);
		const generation = this.#dialogGeneration;
		const done = await this.errors.run(async () => {
			const { key, secret } = await this.#deps.service.create(request);
			this.keys = [key, ...this.keys];
			if (draft.root) this.rootNames[draft.root.id] = draft.root.name;
			if (generation !== this.#dialogGeneration) return false;
			this.created = { key, secret, connectionUrl: connectionUrl(key.kind, this.#deps.endpoints) };
			this.copied = false;
			return true;
		});
		return done === true;
	}

	async copy(): Promise<void> {
		const secret = this.created?.secret;
		if (!secret) return;
		await this.errors.run(async () => {
			await this.#deps.clipboard.writeText(secret);
			this.copied = true;
		});
	}

	async openPicker(): Promise<void> {
		const picker = new RootFolderPickerVM(this.#deps.files, this.errors);
		this.picker = picker;
		await picker.open();
	}

	/** Takes the picker's highlighted folder as the root and closes the picker. */
	usePickedFolder(): void {
		const picked = this.picker?.picked;
		if (!picked) return;
		this.draft.root = picked;
		this.picker = null;
	}

	closePicker(): void {
		this.picker = null;
	}

	clearRoot(): void {
		this.draft.root = null;
	}

	askRevoke(key: AccessKey): void {
		this.confirming = key;
	}

	cancelRevoke(): void {
		this.confirming = null;
	}

	/**
	 * Revokes the credential awaiting confirmation; it leaves the list once the API confirms, or
	 * answers 404 because it was already revoked elsewhere.
	 */
	async confirmRevoke(): Promise<void> {
		const key = this.confirming;
		if (!key) return;
		await this.errors.run(async () => {
			await this.#deps.service.revoke(key.id).catch(ignoreNotFound);
			this.keys = this.keys.filter((k) => k.id !== key.id);
			this.confirming = null;
		});
	}

	#resetDialog(): void {
		this.#dialogGeneration += 1;
		this.created = null;
		this.copied = false;
		this.formError = null;
		this.picker = null;
		this.draft = { ...EMPTY_ACCESS_KEY_DRAFT };
	}

	#request(draft: AccessKeyDraft): NewAccessKey {
		const now = (this.#deps.now ?? Date.now)();
		return {
			kind: draft.kind,
			label: draft.label.trim(),
			readOnly: draft.readOnly,
			rootId: draft.root?.id ?? null,
			expiresAt: expiresAfterDays(now, expiryDays(draft.expiresInDays))
		};
	}

	/** Looks up the names of root folders not named yet; a folder that fails stays unnamed (null). */
	async #nameRoots(): Promise<void> {
		const unnamed = this.keys.map((k) => k.rootId).filter((id): id is string => !!id && !(id in this.rootNames));
		const ids = unnamed.filter((id, index) => unnamed.indexOf(id) === index);
		await Promise.all(
			ids.map(async (id) => {
				const name = await this.#deps.files.getFile(id).then(
					(file) => file.name,
					() => null
				);
				this.rootNames[id] = name;
			})
		);
	}
}
