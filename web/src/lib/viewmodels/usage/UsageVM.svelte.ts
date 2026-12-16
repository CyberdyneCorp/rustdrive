import type { ChangeBatch, ChangeSource } from '$lib/models/changes/ChangeFeed';
import type { UsageApi } from '$lib/models/usage/UsageApi';
import { changesUsage, usagePercent, type QuotaScope, type Usage } from '$lib/models/usage/types';
import type { Timers } from '../ErrorPresenterVM.svelte';

/** How often the figures are read again while nothing else asked for it. */
export const USAGE_REFRESH_MS = 60_000;

/** The level a figure is drawn at: below 80 %, a warning level, or at the limit. */
export type UsageBand = 0 | 80 | 95 | 100;

/** One figure of the usage bar: the caller's against their cap, or the organization's against its limit. */
export interface UsageFigure {
	scope: QuotaScope;
	usedBytes: number;
	/** null: unlimited, so no percentage is shown. */
	limitBytes: number | null;
	percent: number | null;
	band: UsageBand;
}

/** What the warning banner says: whose limit, how full, and what is left. */
export interface UsageWarning {
	scope: QuotaScope;
	band: 80 | 95 | 100;
	freeBytes: number;
	/** At 100 % the banner cannot be dismissed. */
	permanent: boolean;
}

export interface UsageDeps {
	api: Pick<UsageApi, 'usage'>;
	/** The page's change feed: uploads, deletes and (for admins and the named user) quota events. */
	changes?: ChangeSource;
	timers?: Timers;
}

const browserTimers: Timers = {
	setTimeout: (callback, ms) => globalThis.setTimeout(callback, ms),
	clearTimeout: (handle) => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>)
};

/** The server's level (with its hysteresis) as a band. */
function band(level: number): UsageBand {
	if (level >= 100) return 100;
	if (level >= 95) return 95;
	return level >= 80 ? 80 : 0;
}

function figure(scope: QuotaScope, usedBytes: number, limitBytes: number | null | undefined, level: number): UsageFigure {
	const limit = limitBytes ?? null;
	return { scope, usedBytes, limitBytes: limit, percent: usagePercent(usedBytes, limit), band: limit === null ? 0 : band(level) };
}

/**
 * The storage usage of the app shell (quotas Q19): reads `GET /v1/usage` on start, every 60 s,
 * and after every change that can move the counters (an upload, a delete, a quota event), and
 * derives the usage bar's figures and the warning banner. A failed read keeps the last figures:
 * the bar is informative, the server enforces the limits.
 *
 * The banner shows at 80 % or more of the organization's limit or the caller's cap. Dismissing
 * it hides it for this session (this view model lives until sign-out) until the level rises; at
 * 100 % it cannot be dismissed.
 */
export class UsageVM {
	usage = $state<Usage | null>(null);
	/** The band the user dismissed the banner at; it shows again above it. */
	dismissedBand = $state<UsageBand>(0);

	readonly #deps: UsageDeps;
	readonly #timers: Timers;
	#timer: unknown = null;
	#unsubscribe: (() => void) | null = null;
	#reading: Promise<void> | null = null;
	/** Counts stops, so a tick from before the last stop schedules nothing. */
	#run = 0;

	constructor(deps: UsageDeps) {
		this.#deps = deps;
		this.#timers = deps.timers ?? browserTimers;
	}

	/** The caller's figure when they have a cap, then the organization's. */
	get figures(): UsageFigure[] {
		const usage = this.usage;
		if (!usage) return [];
		const tenant = figure('tenant', usage.tenant.usedBytes, usage.tenant.limitBytes, usage.tenant.level);
		if (usage.caller.capBytes === null || usage.caller.capBytes === undefined) return [tenant];
		return [figure('user', usage.caller.usedBytes, usage.caller.capBytes, usage.caller.level), tenant];
	}

	/** The fullest limited figure at 80 % or more, or null; the organization wins a tie. */
	get warning(): UsageWarning | null {
		const worst = this.figures.filter((f) => f.band > 0).sort((a, b) => b.band - a.band || (a.scope === 'tenant' ? -1 : 1))[0];
		if (!worst || worst.limitBytes === null || worst.band === 0) return null;
		return {
			scope: worst.scope,
			band: worst.band,
			freeBytes: Math.max(0, worst.limitBytes - worst.usedBytes),
			permanent: worst.band === 100
		};
	}

	/** The banner to show: the warning unless the user dismissed it at this band or above. */
	get banner(): UsageWarning | null {
		const warning = this.warning;
		if (!warning || (!warning.permanent && warning.band <= this.dismissedBand)) return null;
		return warning;
	}

	dismiss(): void {
		const warning = this.warning;
		if (warning && !warning.permanent) this.dismissedBand = warning.band;
	}

	/** Reads the figures now and keeps them fresh until `stop()`. */
	start(): void {
		this.stop();
		this.#unsubscribe = this.#deps.changes?.subscribe((batch) => this.onChanges(batch)) ?? null;
		void this.#tick(this.#run);
	}

	stop(): void {
		this.#run += 1;
		this.#unsubscribe?.();
		this.#unsubscribe = null;
		if (this.#timer !== null) this.#timers.clearTimeout(this.#timer);
		this.#timer = null;
	}

	/** Reads `GET /v1/usage`; concurrent calls share one request. */
	refresh(): Promise<void> {
		this.#reading ??= this.#read().finally(() => {
			this.#reading = null;
		});
		return this.#reading;
	}

	onChanges(batch: ChangeBatch): void {
		if (batch.resync || batch.changes.some((change) => changesUsage(change.kind))) void this.refresh();
	}

	async #tick(run: number): Promise<void> {
		await this.refresh();
		if (run !== this.#run) return;
		this.#timer = this.#timers.setTimeout(() => void this.#tick(run), USAGE_REFRESH_MS);
	}

	async #read(): Promise<void> {
		try {
			this.usage = await this.#deps.api.usage();
		} catch {
			// Keep the last figures; the next tick reads again.
		}
	}
}
