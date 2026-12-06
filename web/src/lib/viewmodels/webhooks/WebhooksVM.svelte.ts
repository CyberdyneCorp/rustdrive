import { MANAGE_WEBHOOKS, type Webhook } from '$lib/models/webhooks/types';
import type { WebhooksApi } from '$lib/models/webhooks/WebhooksApi';
import { ApiError } from '$lib/models/problem';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { RootFolderPickerVM, type PickerDriveApi } from '../accessKeys/RootFolderPickerVM.svelte';
import type { Clipboard } from '../share/shareSupport';
import { draftFromWebhook, EMPTY_WEBHOOK_DRAFT, filterFromDraft, webhookDraftProblem, type WebhookDraft } from './webhookDraft';
import { WebhookDeliveriesVM } from './WebhookDeliveriesVM.svelte';

/** A just-created subscription: the only time its signing secret is known. */
export interface CreatedSecret {
	webhook: Webhook;
	secret: string;
}

export interface WebhooksDeps {
	api: WebhooksApi;
	/** The caller's product permissions (`GET /v1/me`). */
	permissions: () => Promise<readonly string[]>;
	/** Names the filter folders of listed subscriptions, and feeds the folder picker. */
	files: PickerDriveApi;
	clipboard: Clipboard;
	timers?: Timers;
}

function ignoreNotFound(error: unknown): void {
	if (!(error instanceof ApiError && error.status === 404)) throw error;
}

/**
 * Settings → Webhooks: the caller's subscriptions (a tenant admin's: every one) with their status
 * and why one is disabled, the create and edit dialog, disable and re-enable, delete after a
 * confirmation, and each subscription's delivery log.
 *
 * The signing secret lives only in `created`, which closing the dialog clears; a create that
 * resolves after its dialog was closed drops the secret unseen. Every write action is hidden
 * without `drive.webhooks.manage` (and until the permissions are known); the API still answers a
 * direct attempt with 403.
 */
export class WebhooksVM {
	webhooks = $state<Webhook[]>([]);
	loaded = $state(false);
	canManage = $state(false);
	dialogOpen = $state(false);
	/** The subscription the dialog edits; null while it creates one. */
	editing = $state<Webhook | null>(null);
	draft = $state<WebhookDraft>({ ...EMPTY_WEBHOOK_DRAFT });
	formError = $state<string | null>(null);
	picker = $state<RootFolderPickerVM | null>(null);
	created = $state<CreatedSecret | null>(null);
	copied = $state(false);
	/** The subscription whose deletion awaits confirmation. */
	confirming = $state<Webhook | null>(null);
	/** The delivery log being shown. */
	log = $state<WebhookDeliveriesVM | null>(null);
	/** Filter folder names by ID; null when the folder can no longer be opened. */
	folderNames = $state<Record<string, string | null>>({});
	readonly errors: ErrorPresenterVM;
	readonly #deps: WebhooksDeps;
	#dialogGeneration = 0;

	constructor(deps: WebhooksDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	/** Loads the list and the permissions independently; a failed permission lookup keeps writes hidden. */
	async open(): Promise<void> {
		let listed = false;
		await this.errors.run(async () => {
			const [permissions, webhooks] = await Promise.allSettled([this.#deps.permissions(), this.#deps.api.list()]);
			this.canManage = permissions.status === 'fulfilled' && permissions.value.includes(MANAGE_WEBHOOKS);
			if (webhooks.status === 'fulfilled') {
				this.webhooks = webhooks.value;
				this.loaded = listed = true;
			}
			const failed = [webhooks, permissions].find((result) => result.status === 'rejected');
			if (failed) throw failed.reason;
		});
		if (listed) await this.#nameFolders();
	}

	openCreate(): void {
		if (!this.canManage) return;
		this.#resetDialog();
		this.dialogOpen = true;
	}

	openEdit(webhook: Webhook): void {
		if (!this.canManage) return;
		this.#resetDialog();
		this.editing = webhook;
		this.draft = draftFromWebhook(webhook, this.folderNames);
		this.dialogOpen = true;
	}

	/** Closes the dialog and forgets a new secret for good. */
	closeDialog(): void {
		this.#resetDialog();
		this.dialogOpen = false;
	}

	/** Creates or updates from the draft; resolves to whether it was saved. */
	async save(): Promise<boolean> {
		const draft = this.draft;
		this.formError = webhookDraftProblem(draft);
		if (this.formError) return false;
		for (const folder of draft.folders) if (!(folder.id in this.folderNames)) this.folderNames[folder.id] = folder.name;
		const editing = this.editing;
		const generation = this.#dialogGeneration;
		const input = { targetUrl: draft.targetUrl.trim(), filter: filterFromDraft(draft) };
		const done = await this.errors.run(async () => {
			if (editing) {
				this.#replace(await this.#deps.api.update(editing.id, input));
				if (generation === this.#dialogGeneration) this.closeDialog();
				return true;
			}
			const { secret, ...webhook } = await this.#deps.api.create(input);
			this.webhooks = [webhook, ...this.webhooks];
			if (generation !== this.#dialogGeneration) return false;
			this.created = { webhook, secret };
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

	/** Adds the picker's highlighted folder to the filter and closes the picker. */
	usePickedFolder(): void {
		const picked = this.picker?.picked;
		if (!picked) return;
		if (!this.draft.folders.some((folder) => folder.id === picked.id)) this.draft.folders = [...this.draft.folders, picked];
		this.picker = null;
	}

	closePicker(): void {
		this.picker = null;
	}

	removeFolder(folderId: string): void {
		this.draft.folders = this.draft.folders.filter((folder) => folder.id !== folderId);
	}

	/** Disables (`active: false`) or re-enables a subscription; re-enabling clears its failure window. */
	async setActive(webhook: Webhook, active: boolean): Promise<void> {
		if (!this.canManage) return;
		await this.errors.run(async () => this.#replace(await this.#deps.api.update(webhook.id, { active })));
	}

	askDelete(webhook: Webhook): void {
		if (this.canManage) this.confirming = webhook;
	}

	cancelDelete(): void {
		this.confirming = null;
	}

	/** Deletes the subscription awaiting confirmation (already gone elsewhere: 404, also fine). */
	async confirmDelete(): Promise<void> {
		const webhook = this.confirming;
		if (!webhook) return;
		await this.errors.run(async () => {
			await this.#deps.api.remove(webhook.id).catch(ignoreNotFound);
			this.webhooks = this.webhooks.filter((w) => w.id !== webhook.id);
			if (this.log?.webhook.id === webhook.id) this.log = null;
			this.confirming = null;
		});
	}

	async showDeliveries(webhook: Webhook): Promise<void> {
		const log = new WebhookDeliveriesVM({ api: this.#deps.api, webhook, canReplay: this.canManage, timers: this.#deps.timers });
		this.log = log;
		await log.open();
	}

	closeDeliveries(): void {
		this.log = null;
	}

	#replace(updated: Webhook): void {
		this.webhooks = this.webhooks.map((w) => (w.id === updated.id ? updated : w));
	}

	#resetDialog(): void {
		this.#dialogGeneration += 1;
		this.editing = null;
		this.created = null;
		this.copied = false;
		this.formError = null;
		this.picker = null;
		this.draft = { ...EMPTY_WEBHOOK_DRAFT, folders: [], driveIds: [] };
	}

	/** Looks up the names of filter folders not named yet; one that fails stays unnamed (null). */
	async #nameFolders(): Promise<void> {
		const ids = new Set(this.webhooks.flatMap((w) => w.filter.folderIds ?? []).filter((id) => !(id in this.folderNames)));
		await Promise.all(
			[...ids].map(async (id) => {
				this.folderNames[id] = await this.#deps.files.getFile(id).then(
					(file) => file.name,
					() => null
				);
			})
		);
	}
}
