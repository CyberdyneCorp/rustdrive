import type { UsageApi } from '$lib/models/usage/UsageApi';
import { ADMIN_QUOTAS, lastDays, type AdminUsage, type UsageSnapshot, type UserUsage } from '$lib/models/usage/types';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';

/** Users per page of the table. */
export const USER_PAGE_SIZE = 50;
/** Days of the usage chart. */
export const CHART_DAYS = 30;
const GIB = 1024 ** 3;

export interface UsageAdminDeps {
	api: UsageApi;
	/** The caller's product permissions (`GET /v1/me`). */
	permissions: () => Promise<readonly string[]>;
	/** The current time in ms, for the chart's 30-day window; tests pass a fixed one. */
	now?: () => number;
	timers?: Timers;
}

/** The cap being edited: whose, and the value typed (GB, decimals allowed). */
export interface CapDraft {
	subject: string;
	gigabytes: string;
	error: string | null;
}

/** Bytes of a typed GB value (binary, as sizes are shown), or null when it is not a positive number. */
export function capBytesOf(gigabytes: string): number | null {
	const value = Number(gigabytes.trim());
	if (gigabytes.trim() === '' || !Number.isFinite(value) || value <= 0) return null;
	return Math.round(value * GIB);
}

/**
 * Admin → Usage (quotas Q19): the plan and its state (read-only: operators set plans and
 * overrides), a plan refresh, the last 30 days of usage, and the users with their caps, which can
 * be set, changed or cleared.
 *
 * The screen asks for the caller's permissions first and calls the admin usage endpoints only
 * when they include `drive.admin.quotas`; otherwise it is "not authorized" and requests nothing.
 */
export class UsageAdminVM {
	/** null until the permissions are known. */
	authorized = $state<boolean | null>(null);
	overview = $state<AdminUsage | null>(null);
	users = $state<UserUsage[]>([]);
	nextPageToken = $state<string | undefined>(undefined);
	snapshots = $state<UsageSnapshot[]>([]);
	draft = $state<CapDraft | null>(null);
	/** Set after a refresh was queued: the plan changes once the worker ran the sync. */
	refreshQueued = $state(false);
	readonly errors: ErrorPresenterVM;
	readonly #deps: UsageAdminDeps;

	constructor(deps: UsageAdminDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	/** The highest used bytes of the chart, for its scale; at least 1. */
	get chartMax(): number {
		return Math.max(1, ...this.snapshots.map((s) => Math.max(s.peakBytes, s.usedBytes, s.limitBytes ?? 0)));
	}

	/** Checks the permission, then loads the plan, the chart and the first page of users. */
	async open(): Promise<void> {
		await this.errors.run(async () => {
			const permissions = await this.#deps.permissions();
			this.authorized = permissions.includes(ADMIN_QUOTAS);
			if (this.authorized) await this.#load();
		});
	}

	async reload(): Promise<void> {
		if (this.authorized) await this.errors.run(() => this.#load());
	}

	async loadMore(): Promise<void> {
		const pageToken = this.nextPageToken;
		if (!pageToken) return;
		const page = await this.errors.run(() => this.#deps.api.users({ pageSize: USER_PAGE_SIZE, pageToken }));
		if (!page) return;
		this.users = [...this.users, ...page.users];
		this.nextPageToken = page.nextPageToken ?? undefined;
	}

	async refreshPlan(): Promise<void> {
		const done = await this.errors.run(async () => {
			await this.#deps.api.refreshPlan();
			return true;
		});
		this.refreshQueued = done === true;
	}

	editCap(user: UserUsage): void {
		const gigabytes = user.capBytes === null || user.capBytes === undefined ? '' : String(+(user.capBytes / GIB).toFixed(2));
		this.draft = { subject: user.subject, gigabytes, error: null };
	}

	cancelEdit(): void {
		this.draft = null;
	}

	/** Saves the draft cap; the row shows the server's answer. */
	async saveCap(): Promise<boolean> {
		const draft = this.draft;
		if (!draft) return false;
		const capBytes = capBytesOf(draft.gigabytes);
		if (capBytes === null) {
			draft.error = 'Enter a size in GB greater than 0.';
			return false;
		}
		const saved = await this.errors.run(() => this.#deps.api.setCap(draft.subject, capBytes));
		if (!saved) return false;
		this.#replace(saved);
		if (this.draft === draft) this.draft = null;
		return true;
	}

	async clearCap(user: UserUsage): Promise<boolean> {
		const done = await this.errors.run(async () => {
			await this.#deps.api.clearCap(user.subject);
			return true;
		});
		if (!done) return false;
		this.#replace({ ...user, capBytes: null });
		if (this.draft?.subject === user.subject) this.draft = null;
		return true;
	}

	#replace(user: UserUsage): void {
		this.users = this.users.map((row) => (row.subject === user.subject ? user : row));
	}

	async #load(): Promise<void> {
		const { from, to } = lastDays((this.#deps.now ?? Date.now)(), CHART_DAYS);
		const [overview, page, snapshots] = await Promise.all([
			this.#deps.api.adminUsage(),
			this.#deps.api.users({ pageSize: USER_PAGE_SIZE }),
			this.#deps.api.snapshots(from, to)
		]);
		this.overview = overview;
		this.users = page.users;
		this.nextPageToken = page.nextPageToken ?? undefined;
		this.snapshots = snapshots;
	}
}
