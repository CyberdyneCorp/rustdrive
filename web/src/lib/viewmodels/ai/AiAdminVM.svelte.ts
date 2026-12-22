import type { AiAdminApi } from '$lib/models/ai/AiAdminApi';
import { ADMIN_AI, type AdminAi, type ShownProvider } from '$lib/models/ai/types';
import { ApiError } from '$lib/models/problem';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';

export interface AiAdminDeps {
	api: AiAdminApi;
	/** The caller's product permissions (`GET /v1/me`). */
	permissions: () => Promise<readonly string[]>;
	timers?: Timers;
}

/**
 * Admin → AI (web-ai-insights spec): the operator's provider and notice, the organization's
 * consent to them, and its use. A consent names the provider and notice on the screen; when the
 * operator changed them since (409), nothing is allowed and the new notice is shown to be read.
 *
 * Without `drive.admin.ai` the screen is "not authorized" and requests nothing.
 */
export class AiAdminVM {
	/** null until the permissions are known. */
	authorized = $state<boolean | null>(null);
	overview = $state.raw<AdminAi | null>(null);
	/** The operator has the feature off. A consent given before can still be withdrawn. */
	off = $state(false);
	/** The last consent was refused because the provider or its notice had changed. */
	noticeChanged = $state(false);
	/** The withdrawal waits for its confirmation. */
	withdrawing = $state(false);
	/** The outcome of the last change, announced politely. */
	notice = $state<string | null>(null);
	readonly errors: ErrorPresenterVM;
	readonly #deps: AiAdminDeps;

	constructor(deps: AiAdminDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	get canConsent(): boolean {
		return !!this.overview?.provider && this.overview.state !== 'in_force';
	}

	/** While the feature is off the API does not say whether there is a consent, so it is offered. */
	get canWithdraw(): boolean {
		const state = this.overview?.state;
		return state === 'in_force' || state === 'lapsed' || (this.off && state === undefined);
	}

	async open(): Promise<void> {
		await this.errors.run(async () => {
			this.authorized = (await this.#deps.permissions()).includes(ADMIN_AI);
			if (this.authorized) this.#show(await this.#deps.api.status());
		});
	}

	/** Consents to what is on the screen. */
	async consent(): Promise<void> {
		const shown = this.overview?.provider;
		if (!shown || !this.canConsent || this.errors.busy) return;
		await this.errors.run(async () => {
			this.noticeChanged = false;
			this.notice = null;
			this.#show(await this.#consentTo(shown));
			if (this.overview?.state === 'in_force') this.notice = 'AI processing is allowed.';
		});
	}

	askWithdraw(): void {
		if (this.canWithdraw) this.withdrawing = true;
	}

	cancelWithdraw(): void {
		this.withdrawing = false;
	}

	async withdraw(): Promise<void> {
		if (!this.withdrawing || this.errors.busy) return;
		this.withdrawing = false;
		await this.errors.run(async () => {
			this.noticeChanged = false;
			this.notice = null;
			const answer = await this.#deps.api.withdraw();
			this.#show(answer);
			this.notice = answer ? 'Consent withdrawn. Insights are no longer shown and are being deleted.' : 'There was no consent to withdraw.';
		});
	}

	/** The state after consenting to `shown`, or the current one when `shown` is out of date. */
	async #consentTo(shown: ShownProvider): Promise<AdminAi | null> {
		try {
			return await this.#deps.api.consent(shown);
		} catch (error) {
			if (!(error instanceof ApiError) || error.status !== 409) throw error;
			this.noticeChanged = true;
			return this.#deps.api.status();
		}
	}

	#show(overview: AdminAi | null): void {
		this.overview = overview;
		this.off = !overview?.provider;
	}
}
