import { fail, forbidden, pageOfItems } from '../fakeRules';
import type { UsageApi, UserUsageQuery } from './UsageApi';
import type { AdminUsage, Usage, UsageSnapshot, UserUsage, UserUsagePage } from './types';

const GIB = 1024 ** 3;

/** In-memory usage: one tenant, the caller `me`, and the users an admin lists and caps. */
export class FakeUsageApi implements UsageApi {
	current: Usage = {
		tenant: { usedBytes: 30 * GIB, pendingBytes: 0, limitBytes: 100 * GIB, level: 0, plan: 'pro' },
		caller: { usedBytes: 4 * GIB, pendingBytes: 0, capBytes: null, level: 0 },
		enforced: true
	};
	plan: Omit<AdminUsage, 'tenant' | 'caller' | 'enforced'> = {
		planStatus: 'operator',
		syncedAt: '2026-12-14T10:00:00Z',
		reconciledAt: '2026-12-14T09:00:00Z',
		overrideBytes: null,
		overrideReason: null
	};
	userRows: UserUsage[] = [];
	daily: UsageSnapshot[] = [];
	isAdmin = true;
	refreshes = 0;
	/** When set, the next call rejects with it. */
	failNext: Error | null = null;

	async usage(): Promise<Usage> {
		this.#maybeFail();
		return structuredClone(this.current);
	}

	async adminUsage(): Promise<AdminUsage> {
		this.#admin();
		return { ...structuredClone(this.current), ...structuredClone(this.plan) };
	}

	async users(query: UserUsageQuery = {}): Promise<UserUsagePage> {
		this.#admin();
		const page = pageOfItems(this.userRows, query.pageSize ?? 100, query.pageToken);
		return { users: structuredClone(page.items), nextPageToken: page.nextPageToken };
	}

	async setCap(subject: string, capBytes: number): Promise<UserUsage> {
		const user = this.#user(subject);
		user.capBytes = capBytes;
		return structuredClone(user);
	}

	async clearCap(subject: string): Promise<void> {
		this.#user(subject).capBytes = null;
	}

	async refreshPlan(): Promise<void> {
		this.#admin();
		this.refreshes += 1;
	}

	async snapshots(): Promise<UsageSnapshot[]> {
		this.#admin();
		return structuredClone(this.daily);
	}

	#user(subject: string): UserUsage {
		this.#admin();
		const user = this.userRows.find((row) => row.subject === subject);
		if (!user) fail(422, 'invalid_subject', 'That user is not a member of the organization.');
		return user;
	}

	#admin(): void {
		this.#maybeFail();
		if (!this.isAdmin) forbidden();
	}

	#maybeFail(): void {
		const error = this.failNext;
		this.failNext = null;
		if (error) throw error;
	}
}
