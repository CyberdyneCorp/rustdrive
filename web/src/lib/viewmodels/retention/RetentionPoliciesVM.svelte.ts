import type { DriveApi } from '$lib/models/drive/DriveApi';
import { ApiError } from '$lib/models/problem';
import type { RetentionApi } from '$lib/models/retention/RetentionApi';
import {
	allRules,
	INSTALLATION_SOURCE,
	sameRules,
	TENANT_SCOPE,
	type RetentionPolicy,
	type RetentionPreview,
	type RetentionRules
} from '$lib/models/retention/types';
import { RootFolderPickerVM } from '../accessKeys/RootFolderPickerVM.svelte';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { draftOf, rulesOf, type PolicyDraft } from './policyDraft';
import { lookUpScopeNames } from './scopeNames';

export type PoliciesDriveApi = Pick<DriveApi, 'getFile' | 'getDrive' | 'listDrives' | 'listChildren'>;

export interface RetentionPoliciesDeps {
	api: RetentionApi;
	/** Names of the folders the caller can open, and the folder picker. */
	files: PoliciesDriveApi;
	timers?: Timers;
}

/** The policy being changed: its rules as typed, then the preview the confirmation is for. */
export interface PolicyEditor {
	policy: RetentionPolicy;
	draft: PolicyDraft;
	/** The server's preview and the exact rules it was made for; the rules are locked meanwhile. */
	previewed: { rules: RetentionRules; preview: RetentionPreview } | null;
	formError: string | null;
}

/** What the last change did, for the status line. */
export type PolicyNotice = 'saved' | 'scheduled' | 'cancelled' | 'not_waiting';

export const PREVIEW_EXPIRED = 'This preview is no longer valid. Preview the change again.';
export const FOLDER_NOT_FOUND = 'No folder with this ID was found.';
const UNCHANGED = 'These rules are already in force.';

const isStatus = (error: unknown, ...statuses: number[]) =>
	error instanceof ApiError && statuses.includes(error.status);

/**
 * Admin → Retention, policies (retention R2, R3): the organization's policy and every folder's,
 * with the values that apply and where each comes from.
 *
 * Every change goes through the server's preview, which says whether it can delete content sooner,
 * how much would be due and when it would apply. Confirming sends all rules, the inherited ones as
 * `null`, with the preview's token. A failed confirmation drops the preview: the token is
 * single-use and ends when any policy changes. A change that waits for its time can be cancelled.
 */
export class RetentionPoliciesVM {
	policies = $state<RetentionPolicy[]>([]);
	loaded = $state(false);
	editor = $state<PolicyEditor | null>(null);
	notice = $state<PolicyNotice | null>(null);
	/** The typed ID of a folder to set a policy on, for one the caller cannot open. */
	folderId = $state('');
	folderError = $state<string | null>(null);
	picker = $state<RootFolderPickerVM | null>(null);
	readonly errors: ErrorPresenterVM;
	readonly editorErrors: ErrorPresenterVM;
	readonly #deps: RetentionPoliciesDeps;
	#names = $state<Record<string, string | null>>({});

	constructor(deps: RetentionPoliciesDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
		this.editorErrors = new ErrorPresenterVM(deps.timers);
	}

	async open(): Promise<void> {
		await this.errors.run(() => this.#load());
	}

	/** A scope for people: the organization, or a folder's name, or its ID when it has none here. */
	scopeName(scope: string): string {
		return scope === TENANT_SCOPE ? 'Organization' : (this.#names[scope] ?? `Folder ${scope}`);
	}

	/** Where a rule's value comes from, seen from `scope`. */
	sourceText(scope: string, source: string): string {
		if (source === scope) return 'Set here';
		if (source === INSTALLATION_SOURCE) return 'Installation default';
		return source === TENANT_SCOPE ? 'From the organization' : `From ${this.scopeName(source)}`;
	}

	edit(policy: RetentionPolicy): void {
		this.notice = null;
		this.editorErrors.dismiss();
		this.editor = {
			policy,
			draft: draftOf(allRules(policy.inForce?.rules)),
			previewed: null,
			formError: null
		};
	}

	closeEditor(): void {
		this.editor = null;
	}

	/** Opens the editor of the folder whose ID was typed. */
	async editTypedFolder(): Promise<void> {
		const id = this.folderId.trim();
		if (id === '') this.folderError = 'Enter a folder ID.';
		else if (await this.#editFolder(id)) this.folderId = '';
	}

	async openPicker(): Promise<void> {
		const picker = new RootFolderPickerVM(this.#deps.files, this.errors);
		this.picker = picker;
		await picker.open();
	}

	closePicker(): void {
		this.picker = null;
	}

	async usePickedFolder(): Promise<void> {
		const picked = this.picker?.picked;
		if (picked && (await this.#editFolder(picked.id))) this.picker = null;
	}

	/** Asks the server what the typed rules would do; changes nothing. */
	async preview(): Promise<void> {
		const editor = this.editor;
		if (!editor || this.editorErrors.busy) return;
		const parsed = rulesOf(editor.draft);
		editor.formError = 'error' in parsed ? parsed.error : this.#unchanged(editor.policy, parsed.rules);
		if ('error' in parsed || editor.formError) return;
		const { rules } = parsed;
		await this.editorErrors.run(async () => {
			const preview = await this.#deps.api.preview(editor.policy.scope, rules);
			editor.policy = preview.current;
			editor.previewed = { rules, preview };
		});
	}

	/** Back to the rules; the preview is dropped. */
	changeRules(): void {
		if (this.editor) this.editor.previewed = null;
	}

	/** Saves the previewed rules with the preview's token. */
	async confirm(): Promise<void> {
		const editor = this.editor;
		const previewed = editor?.previewed;
		if (!editor || !previewed || this.editorErrors.busy) return;
		const token = previewed.preview.confirmationToken ?? null;
		const saved = await this.editorErrors.run(() => this.#save(editor, $state.snapshot(previewed.rules), token));
		if (saved) {
			if (this.editor === editor) this.editor = null;
			this.notice = saved.pending ? 'scheduled' : 'saved';
			await this.open();
			return;
		}
		editor.previewed = null;
		// Not again with a token that may be spent: only a new preview can be confirmed.
		if (this.editorErrors.error) this.editorErrors.error = { ...this.editorErrors.error, retryable: false };
	}

	/** Cancels the change that waits for its time; the rules in force stay. */
	async cancelPending(policy: RetentionPolicy): Promise<void> {
		this.notice = null;
		await this.errors.run(async () => {
			try {
				await this.#deps.api.cancelPending(policy.scope);
				this.notice = 'cancelled';
			} catch (error) {
				if (!isStatus(error, 404)) throw error;
				this.notice = 'not_waiting';
			}
			await this.#load();
		});
	}

	/** The saved policy, or null when the preview does not hold any more. */
	async #save(editor: PolicyEditor, rules: RetentionRules, token: string | null): Promise<RetentionPolicy | null> {
		try {
			return await this.#deps.api.setPolicy(editor.policy.scope, rules, token);
		} catch (error) {
			if (!isStatus(error, 409)) throw error;
			editor.formError = PREVIEW_EXPIRED;
			return null;
		}
	}

	#unchanged(policy: RetentionPolicy, rules: RetentionRules): string | null {
		return !policy.pending && sameRules(allRules(policy.inForce?.rules), rules) ? UNCHANGED : null;
	}

	async #editFolder(id: string): Promise<boolean> {
		this.folderError = null;
		const found = await this.errors.run(async () => {
			const policy = await this.#deps.api.policy(id).catch((error: unknown) => {
				// 400: not a folder's ID at all, or a file's.
				if (isStatus(error, 400, 404)) return null;
				throw error;
			});
			if (policy) await this.#lookUpNames([policy]);
			return { policy };
		});
		if (!found) return false;
		if (!found.policy) {
			this.folderError = FOLDER_NOT_FOUND;
			return false;
		}
		this.edit(found.policy);
		return true;
	}

	async #load(): Promise<void> {
		const policies = await this.#deps.api.policies();
		await this.#lookUpNames(policies);
		this.policies = policies;
		this.loaded = true;
	}

	/** Names the scopes and the folders their values come from. */
	async #lookUpNames(policies: RetentionPolicy[]): Promise<void> {
		const ids = policies.flatMap(({ scope, effective }) => [
			scope,
			effective.trashDays.source,
			effective.versionKeepLast?.source,
			effective.versionKeepDays?.source
		]);
		const unknown = ids.filter(
			(id): id is string => !!id && id !== TENANT_SCOPE && id !== INSTALLATION_SOURCE && !(id in this.#names)
		);
		if (unknown.length === 0) return;
		this.#names = { ...this.#names, ...(await lookUpScopeNames(this.#deps.files, unknown)) };
	}
}
