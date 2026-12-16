import type { LegalHoldsApi } from '$lib/models/legalHolds/LegalHoldsApi';
import { MAX_HOLD_TARGETS, type HeldTarget, type HoldChange, type HoldFilter, type HoldTarget, type LegalHold } from '$lib/models/legalHolds/types';
import { ApiError } from '$lib/models/problem';
import { RootFolderPickerVM, type PickerDriveApi } from '../accessKeys/RootFolderPickerVM.svelte';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import {
	emptyHoldDraft,
	holdDraftError,
	reasonError,
	sameTarget,
	typedTarget,
	type DraftTarget,
	type HoldDraft,
	type LiftDraft
} from './holdDraft';

export interface LegalHoldsDeps {
	api: LegalHoldsApi;
	/** The drives and folders the caller can open, for the folder picker. */
	files: PickerDriveApi;
	timers?: Timers;
}

/** What the last change did. `partlyDeleted`: targets a permanent delete had already started on. */
export interface HoldNotice {
	kind: 'placed' | 'extended' | 'lifted';
	name: string;
	added: number;
	partlyDeleted: HoldTarget[];
}

/** The targets of one hold, a page at a time. */
export interface OpenedHold {
	hold: LegalHold;
	targets: HeldTarget[];
	nextPageToken?: string;
}

/** What a refusal of the place and add-targets form means; null: no answer of its own. */
function targetsRefused(error: unknown): string | null {
	if (!(error instanceof ApiError)) return null;
	const messages: Record<number, string> = {
		400: `Rustdrive did not accept these values. A hold has at most ${MAX_HOLD_TARGETS} targets.`,
		404: 'A file, folder or drive was not found. Check the IDs.',
		409: 'This hold is already lifted. Place a new one.',
		422: 'A user was not found. They must have signed in to the organization once.'
	};
	return messages[error.status] ?? null;
}

function liftRefused(error: unknown): string | null {
	if (!(error instanceof ApiError)) return null;
	if (error.status === 409) return 'This hold is already lifted.';
	return error.status === 400 ? 'The name or the reason was not accepted.' : null;
}

/**
 * Admin → Retention, legal holds (retention R7 to R9): list, place, add targets, show targets, and
 * lift with a reason and the typed name.
 *
 * Targets are shown by kind and ID only, as the API answers them: the permission gives no access
 * to the content, and this view model never looks a target up. A folder picked on the form is one
 * the caller can open, so it keeps its name until the form is sent.
 */
export class LegalHoldsVM {
	filter = $state<HoldFilter>('active');
	holds = $state<LegalHold[]>([]);
	nextPageToken = $state<string | undefined>(undefined);
	loaded = $state(false);
	opened = $state<OpenedHold | null>(null);
	draft = $state<HoldDraft | null>(null);
	lifting = $state<LiftDraft | null>(null);
	/** Stays until dismissed or replaced: it can say that content is already gone. */
	notice = $state<HoldNotice | null>(null);
	picker = $state<RootFolderPickerVM | null>(null);
	readonly errors: ErrorPresenterVM;
	readonly dialogErrors: ErrorPresenterVM;
	readonly #deps: LegalHoldsDeps;

	constructor(deps: LegalHoldsDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
		this.dialogErrors = new ErrorPresenterVM(deps.timers);
	}

	async open(): Promise<void> {
		const filter = this.filter;
		await this.errors.run(async () => {
			const page = await this.#deps.api.holds(filter);
			if (filter !== this.filter) return;
			this.holds = page.items;
			this.nextPageToken = page.nextPageToken;
			this.loaded = true;
		});
	}

	async show(filter: HoldFilter): Promise<void> {
		this.filter = filter;
		await this.open();
	}

	async loadMore(): Promise<void> {
		const { filter, nextPageToken } = this;
		if (!nextPageToken || this.errors.busy) return;
		await this.errors.run(async () => {
			const page = await this.#deps.api.holds(filter, nextPageToken);
			if (filter !== this.filter) return;
			this.holds = [...this.holds, ...page.items];
			this.nextPageToken = page.nextPageToken;
		});
	}

	/** Shows what a hold is on. */
	async openTargets(hold: LegalHold): Promise<void> {
		this.dialogErrors.dismiss();
		this.opened = { hold, targets: [] };
		await this.#loadTargets(this.opened);
	}

	async loadMoreTargets(): Promise<void> {
		if (this.opened?.nextPageToken && !this.dialogErrors.busy) await this.#loadTargets(this.opened);
	}

	/** Opens the form of a new hold, or of more targets for an active one. */
	startHold(hold: LegalHold | null = null): void {
		this.dialogErrors.dismiss();
		this.draft = emptyHoldDraft(hold);
	}

	startLift(hold: LegalHold): void {
		this.dialogErrors.dismiss();
		this.lifting = { hold, reason: '', confirmName: '', formError: null };
	}

	closeDialog(): void {
		this.draft = null;
		this.lifting = null;
		this.opened = null;
		this.picker = null;
	}

	dismissNotice(): void {
		this.notice = null;
	}

	/** Adds the typed target to the form; false when its ID is not valid. */
	addTyped(): boolean {
		const draft = this.draft;
		if (!draft) return false;
		const target = typedTarget(draft.kind, draft.id);
		draft.formError = 'error' in target ? target.error : null;
		if ('error' in target) return false;
		this.#addTarget(draft, target);
		draft.id = '';
		return true;
	}

	removeTarget(target: DraftTarget): void {
		const draft = this.draft;
		if (draft) draft.targets = draft.targets.filter((t) => !sameTarget(t.on, target.on));
	}

	async openPicker(): Promise<void> {
		const picker = new RootFolderPickerVM(this.#deps.files, this.dialogErrors);
		this.picker = picker;
		await picker.open();
	}

	closePicker(): void {
		this.picker = null;
	}

	/** A drive's root folder stands for the whole drive. */
	usePickedFolder(): void {
		const picked = this.picker?.picked;
		if (!picked || !this.draft) return;
		this.#addTarget(this.draft, { on: { nodeId: picked.id }, label: picked.name });
		this.picker = null;
	}

	/** Places the hold of the form, or adds its targets to the hold it is for. */
	async saveHold(): Promise<void> {
		const draft = this.draft;
		if (!draft || this.dialogErrors.busy) return;
		// An ID typed but not added yet is meant as a target too.
		if (draft.id.trim() !== '' && !this.addTyped()) return;
		draft.formError = holdDraftError(draft);
		if (draft.formError) return;
		const change = await this.#send(draft, targetsRefused, () => this.#saveDraft(draft));
		if (!change) return;
		this.#closeDraft(draft);
		this.notice = {
			kind: draft.hold ? 'extended' : 'placed',
			name: change.hold.name,
			added: change.added.length,
			partlyDeleted: change.partlyDeleted
		};
		if (draft.hold) this.#replace(change.hold);
		else this.holds = [change.hold, ...this.holds];
	}

	get canLift(): boolean {
		const lifting = this.lifting;
		return lifting !== null && !this.dialogErrors.busy && lifting.confirmName.trim() === lifting.hold.name;
	}

	/** Lifts the hold for good, once its name is typed and a reason is given. */
	async lift(): Promise<void> {
		const lifting = this.lifting;
		if (!lifting || !this.canLift) return;
		lifting.formError = reasonError(lifting.reason);
		if (lifting.formError) return;
		const { hold, reason, confirmName } = lifting;
		const lifted = await this.#send(lifting, liftRefused, () =>
			this.#deps.api.release(hold.id, reason.trim(), confirmName.trim())
		);
		if (!lifted) return;
		if (this.lifting === lifting) this.lifting = null;
		this.notice = { kind: 'lifted', name: lifted.name, added: 0, partlyDeleted: [] };
		if (this.filter === 'active') this.holds = this.holds.filter((h) => h.id !== lifted.id);
		else this.#replace(lifted);
	}

	/**
	 * Sends a form once. A refusal `explain` knows is shown on the form; another failure in the
	 * error panel without a retry, since the change may have been made all the same.
	 */
	async #send<T>(
		form: { formError: string | null },
		explain: (error: unknown) => string | null,
		send: () => Promise<T>
	): Promise<T | null> {
		const answer = await this.dialogErrors.run(() =>
			send().catch((error: unknown) => {
				form.formError = explain(error);
				if (form.formError === null) throw error;
				return null;
			})
		);
		if (this.dialogErrors.error) this.dialogErrors.error = { ...this.dialogErrors.error, retryable: false };
		return answer ?? null;
	}

	#saveDraft(draft: HoldDraft): Promise<HoldChange> {
		const targets = $state.snapshot(draft.targets).map((target) => target.on);
		if (draft.hold) return this.#deps.api.addTargets(draft.hold.id, targets);
		return this.#deps.api.place({ name: draft.name.trim(), reason: draft.reason.trim(), targets });
	}

	#closeDraft(draft: HoldDraft): void {
		if (this.draft !== draft) return;
		this.draft = null;
		this.picker = null;
	}

	#addTarget(draft: HoldDraft, target: DraftTarget): void {
		if (!draft.targets.some((t) => sameTarget(t.on, target.on))) draft.targets = [...draft.targets, target];
	}

	#replace(hold: LegalHold): void {
		this.holds = this.holds.map((h) => (h.id === hold.id ? hold : h));
	}

	async #loadTargets(opened: OpenedHold): Promise<void> {
		await this.dialogErrors.run(async () => {
			const page = await this.#deps.api.targets(opened.hold.id, opened.nextPageToken);
			opened.targets = [...opened.targets, ...page.items];
			opened.nextPageToken = page.nextPageToken;
		});
	}
}
