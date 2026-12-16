import type { AdminUsage, Usage, UsageSnapshot, UserUsage, UserUsagePage } from './types';

export interface UserUsageQuery {
	sort?: 'used' | 'cap';
	pageSize?: number;
	pageToken?: string;
}

/**
 * Storage usage (`/v1/usage`, `/v1/admin/usage*`; quotas Q15). `usage()` needs only a session;
 * every other call needs `rustdrive:admin` and `drive.admin.quotas` (403 otherwise). Failures
 * reject with ApiError: 422 `invalid_subject` for a cap on someone who is not a member.
 */
export interface UsageApi {
	usage(): Promise<Usage>;
	adminUsage(): Promise<AdminUsage>;
	users(query?: UserUsageQuery): Promise<UserUsagePage>;
	/** Sets a user's cap; it may be below their current usage. */
	setCap(subject: string, capBytes: number): Promise<UserUsage>;
	clearCap(subject: string): Promise<void>;
	/** Queues a plan sync (202); the plan changes once the worker ran it. */
	refreshPlan(): Promise<void>;
	/** Daily snapshots, oldest first; `from`/`to` are `YYYY-MM-DD`, default the last 30 days. */
	snapshots(from?: string, to?: string): Promise<UsageSnapshot[]>;
}
