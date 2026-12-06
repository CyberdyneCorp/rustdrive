import { forbidden, pageOfItems } from '../fakeRules';
import type { CreditsApi } from './CreditsApi';
import type { Credits, LedgerEntry } from './types';

/** In-memory credits: admins read the balance and the ledger (newest first), anyone else is 403. */
export class FakeCreditsApi implements CreditsApi {
	balance = '0';
	/** Newest first. */
	readonly ledger: LedgerEntry[] = [];
	isAdmin = true;

	async get(pageToken?: string): Promise<Credits> {
		if (!this.isAdmin) forbidden();
		const page = pageOfItems(this.ledger, 100, pageToken);
		return { balance: this.balance, ledger: structuredClone(page.items), nextPageToken: page.nextPageToken };
	}
}
