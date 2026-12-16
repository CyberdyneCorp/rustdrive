import { ADMIN_LEGAL_HOLD } from '$lib/models/legalHolds/types';
import { ADMIN_RETENTION } from '$lib/models/retention/types';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { LegalHoldsVM, type LegalHoldsDeps } from './LegalHoldsVM.svelte';
import { RetentionPoliciesVM, type RetentionPoliciesDeps } from './RetentionPoliciesVM.svelte';

export interface RetentionAdminDeps {
	retention: RetentionPoliciesDeps['api'];
	legalHolds: LegalHoldsDeps['api'];
	files: RetentionPoliciesDeps['files'];
	/** The caller's product permissions (`GET /v1/me`). */
	permissions: () => Promise<readonly string[]>;
	timers?: Timers;
}

/**
 * Admin → Retention: policies for holders of `drive.admin.retention`, legal holds for holders of
 * `drive.admin.legal_hold`. Neither implies the other. A half without its permission has no view
 * model, so nothing can send a request for it.
 */
export class RetentionAdminVM {
	policies = $state<RetentionPoliciesVM | null>(null);
	legalHolds = $state<LegalHoldsVM | null>(null);
	/** null until the permissions are known; false without either permission. */
	authorized = $state<boolean | null>(null);
	readonly errors: ErrorPresenterVM;
	readonly #deps: RetentionAdminDeps;

	constructor(deps: RetentionAdminDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	/** Reads the permissions, then opens the halves they allow. */
	async open(): Promise<void> {
		const { retention, legalHolds, files, timers } = this.#deps;
		await this.errors.run(async () => {
			const held = await this.#deps.permissions();
			this.policies = held.includes(ADMIN_RETENTION) ? new RetentionPoliciesVM({ api: retention, files, timers }) : null;
			this.legalHolds = held.includes(ADMIN_LEGAL_HOLD) ? new LegalHoldsVM({ api: legalHolds, files, timers }) : null;
			this.authorized = this.policies !== null || this.legalHolds !== null;
			await Promise.all([this.policies?.open(), this.legalHolds?.open()]);
		});
	}
}
