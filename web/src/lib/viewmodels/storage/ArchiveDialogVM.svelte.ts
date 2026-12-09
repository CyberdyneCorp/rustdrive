import { ApiError } from '$lib/models/problem';
import type { StorageApi } from '$lib/models/storage/StorageApi';
import type { ArchiveEstimate, ArchiveMode, ArweaveArchive } from '$lib/models/storage/types';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';

export interface ArchiveDialogDeps {
	storage: Pick<StorageApi, 'estimate' | 'archive'>;
	fileId: string;
	/** Called once the server accepted the archive (202). */
	onArchived?: (archive: ArweaveArchive) => void;
	/**
	 * Called when the server refused the estimate's token (409 `confirmation_invalid`): the
	 * token may have been used by an archive whose answer was lost, so the caller reloads.
	 */
	onRenewed?: () => void;
	timers?: Timers;
}

/** A 402 `insufficient_credits`: the tenant's balance and what the archive needs, in winston. */
export interface CreditShortfall {
	balance: string;
	required: string;
}

function amount(value: unknown, fallback: string): string {
	return typeof value === 'string' && /^\d+$/.test(value) ? value : fallback;
}

/**
 * The Arweave archive dialog of one file (arweave-storage spec, decision C23). Opening it and
 * changing the mode ask the server for an estimate, which uploads nothing; the dialog shows the
 * estimate as sent (cost, size, mode, balance, permanence notice) and never computes a cost.
 * Only `confirm` sends the archive request, with the estimate's single-use token.
 *
 * A 402 shows the shortfall (balance and required amount) and keeps the confirm action off; a
 * 409 `confirmation_invalid` (the token expired or was used) fetches a fresh estimate for the
 * user to review and confirm again. The state updates live inside the presenter's actions, so
 * a retry from the error panel finishes the job the failed attempt started. The mode is fixed
 * while an archive request is in flight.
 */
export class ArchiveDialogVM {
	mode = $state<ArchiveMode>('full');
	estimate = $state<ArchiveEstimate | null>(null);
	shortfall = $state<CreditShortfall | null>(null);
	archived = $state<ArweaveArchive | null>(null);
	/** The previous estimate's token was refused: the shown estimate is a new one to review. */
	renewed = $state(false);
	/** An archive request is in flight. */
	confirming = $state(false);
	readonly errors: ErrorPresenterVM;
	readonly #deps: ArchiveDialogDeps;
	#generation = 0;

	constructor(deps: ArchiveDialogDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	get canConfirm(): boolean {
		return this.estimate !== null && this.shortfall === null && this.archived === null && !this.errors.busy;
	}

	open(): Promise<void> {
		this.renewed = false;
		return this.#estimate();
	}

	async setMode(mode: ArchiveMode): Promise<void> {
		if (mode === this.mode || this.archived || this.confirming) return;
		this.mode = mode;
		this.renewed = false;
		await this.#estimate();
	}

	/** Sends the archive request for the shown estimate: the only call that uploads anything. */
	async confirm(): Promise<void> {
		const estimate = this.estimate;
		if (!estimate || !this.canConfirm) return;
		await this.errors.run(() => this.#archive(estimate));
	}

	async #archive(estimate: ArchiveEstimate): Promise<void> {
		this.confirming = true;
		try {
			await this.#send(estimate);
		} finally {
			this.confirming = false;
		}
	}

	async #send(estimate: ArchiveEstimate): Promise<void> {
		try {
			const archive = await this.#deps.storage.archive(this.#deps.fileId, estimate.mode, estimate.confirmationToken);
			this.archived = archive;
			this.#deps.onArchived?.(archive);
		} catch (error) {
			if (!(error instanceof ApiError)) throw error;
			if (error.status === 402) {
				this.shortfall = { balance: amount(error.body.balance, estimate.balance), required: amount(error.body.required, estimate.cost) };
				return;
			}
			if (error.problem.code !== 'confirmation_invalid') throw error;
			this.renewed = true;
			this.#deps.onRenewed?.();
			await this.#fetchEstimate();
		}
	}

	async #estimate(): Promise<void> {
		await this.errors.run(() => this.#fetchEstimate());
	}

	async #fetchEstimate(): Promise<void> {
		const generation = ++this.#generation;
		const mode = this.mode;
		this.estimate = null;
		this.shortfall = null;
		const estimate = await this.#deps.storage.estimate(this.#deps.fileId, mode);
		if (generation === this.#generation) this.estimate = estimate;
	}
}
