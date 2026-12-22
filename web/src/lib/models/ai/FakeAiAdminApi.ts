import { fail, forbidden } from '../fakeRules';
import type { AiAdminApi } from './AiAdminApi';
import type { AdminAi, AiProviderNotice, ShownProvider } from './types';

const AT = '2026-12-22T10:00:00Z';

/** One organization's consent with the server's rules: only to the provider and notice in force now, else 409. */
export class FakeAiAdminApi implements AiAdminApi {
	readonly calls: string[] = [];
	/** What each consent sent back. */
	readonly consents: ShownProvider[] = [];
	isAdmin = true;
	/** null: the operator has the feature off. */
	provider: AiProviderNotice | null = {
		id: 'example',
		notice: 'Run by Example Org in Lisbon. Nothing is stored or logged.',
		noticeSha256: 'a'.repeat(64),
		encryptedTransport: true
	};
	usage: AdminAi['usage'] = [];
	/** When set, the next call rejects with it. */
	failNext: Error | null = null;
	#consent: NonNullable<AdminAi['consent']> | null = null;

	/** The operator rewrites the notice. */
	changeNotice(notice: string, noticeSha256: string): void {
		this.provider = { ...this.provider!, notice, noticeSha256 };
	}

	async status(): Promise<AdminAi | null> {
		this.#start('status');
		return this.provider ? this.#view() : null;
	}

	async consent(shown: ShownProvider): Promise<AdminAi | null> {
		this.#start('consent');
		this.consents.push({ id: shown.id, noticeSha256: shown.noticeSha256 });
		if (!this.provider) return null;
		if (shown.id !== this.provider.id || shown.noticeSha256 !== this.provider.noticeSha256) fail(409, 'conflict', 'Conflict');
		this.#consent = { providerId: shown.id, noticeSha256: shown.noticeSha256, givenBy: 'ada', givenAt: AT };
		return this.#view();
	}

	async withdraw(): Promise<AdminAi | null> {
		this.#start('withdraw');
		if (this.#consent) this.#consent = { ...this.#consent, withdrawnBy: 'ada', withdrawnAt: AT };
		return this.provider || this.#consent ? this.#view() : null;
	}

	#start(method: string): void {
		this.calls.push(method);
		const error = this.failNext;
		this.failNext = null;
		if (error) throw error;
		if (!this.isAdmin) forbidden();
	}

	#state(): AdminAi['state'] {
		if (!this.#consent) return 'none';
		if (this.#consent.withdrawnAt || !this.provider) return 'withdrawn';
		const { providerId, noticeSha256 } = this.#consent;
		return providerId === this.provider.id && noticeSha256 === this.provider.noticeSha256 ? 'in_force' : 'lapsed';
	}

	#view(): AdminAi {
		return structuredClone({
			state: this.#state(),
			dailyFiles: 500,
			usage: this.usage,
			...(this.provider ? { provider: this.provider } : {}),
			...(this.#consent ? { consent: this.#consent } : {})
		});
	}
}
