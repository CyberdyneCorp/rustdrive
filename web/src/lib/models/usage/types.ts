import type { Schema } from '$lib/api/generated';
import { ApiError } from '../problem';

/** The permission that lets a tenant admin read usage and set user caps (quotas Q15). */
export const ADMIN_QUOTAS = 'drive.admin.quotas';

/** `GET /v1/usage`: the organization's figures and the caller's own. */
export type Usage = Schema<'Usage'>;
/** `GET /v1/admin/usage`: the usage view with the plan's state. */
export type AdminUsage = Schema<'AdminUsage'>;
export type UserUsage = Schema<'UserUsage'>;
export type UserUsagePage = Schema<'UserUsagePage'>;
export type UsageSnapshot = Schema<'UsageSnapshot'>;
export type PlanStatus = Schema<'PlanStatus'>;
/** Whose limit a figure or a refusal is about: the organization's or the user's cap. */
export type QuotaScope = Schema<'QuotaScope'>;

/** Change kinds that move the counters or the levels: the usage is read again after them. */
export const USAGE_CHANGE_PREFIXES = ['file.', 'folder.', 'version.', 'quota.'] as const;

/** Whether a change of `kind` can change the usage figures. */
export function changesUsage(kind: string): boolean {
	return USAGE_CHANGE_PREFIXES.some((prefix) => kind.startsWith(prefix));
}

/** Whole percent of `limit` that `used` is, or null without a limit. */
export function usagePercent(used: number, limit: number | null | undefined): number | null {
	if (limit === null || limit === undefined) return null;
	if (limit <= 0) return 100;
	return Math.floor((used / limit) * 100);
}

/** What a `quota_exceeded` refusal (507) carries; the figures are absent on anonymous routes. */
export interface QuotaRefusal {
	scope: QuotaScope | null;
	limitBytes: number | null;
	usedBytes: number | null;
	requiredBytes: number | null;
}

function numberOrNull(value: unknown): number | null {
	return typeof value === 'number' ? value : null;
}

/** The refusal in `error` when it is a `quota_exceeded` problem, else null. */
export function quotaRefusal(error: unknown): QuotaRefusal | null {
	if (!(error instanceof ApiError) || error.problem.code !== 'quota_exceeded') return null;
	const { scope, limitBytes, usedBytes, requiredBytes } = error.body;
	return {
		scope: scope === 'tenant' || scope === 'user' ? scope : null,
		limitBytes: numberOrNull(limitBytes),
		usedBytes: numberOrNull(usedBytes),
		requiredBytes: numberOrNull(requiredBytes)
	};
}

/** Free bytes under the refused scope's limit, or null when the refusal has no figures. */
export function refusalFreeBytes(refusal: QuotaRefusal): number | null {
	if (refusal.limitBytes === null || refusal.usedBytes === null) return null;
	return Math.max(0, refusal.limitBytes - refusal.usedBytes);
}

const DAY_MS = 86_400_000;

/** `YYYY-MM-DD` (UTC) of the `days` whole days before the one at `nowMs`: yesterday is the last. */
export function lastDays(nowMs: number, days: number): { from: string; to: string } {
	const day = (ms: number) => new Date(ms).toISOString().slice(0, 10);
	return { from: day(nowMs - days * DAY_MS), to: day(nowMs - DAY_MS) };
}
