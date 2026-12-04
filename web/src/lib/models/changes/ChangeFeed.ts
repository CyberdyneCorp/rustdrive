import { ApiError } from '../problem';
import type { Change, ChangesApi } from './ChangesApi';

/** What a subscriber gets after each poll that found something. */
export interface ChangeBatch {
	changes: Change[];
	/**
	 * The cursor had expired, so changes may have been missed: every subscriber should reload
	 * what it shows. `changes` is empty then.
	 */
	resync: boolean;
}

export type ChangeListener = (batch: ChangeBatch) => void;

/** The part of a change feed a view model needs. */
export interface ChangeSource {
	/** Starts delivering batches; returns the function that stops them. */
	subscribe(listener: ChangeListener): () => void;
}

export interface Scheduler {
	setTimeout(callback: () => void, ms: number): unknown;
	clearTimeout(handle: unknown): void;
}

export const DEFAULT_POLL_INTERVAL_MS = 10_000;
export const CHANGE_PAGE_SIZE = 500;

const browserScheduler: Scheduler = {
	setTimeout: (callback, ms) => globalThis.setTimeout(callback, ms),
	clearTimeout: (handle) => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>)
};

function isExpiredCursor(error: unknown): boolean {
	return error instanceof ApiError && error.status === 410;
}

/**
 * Polls the change feed while anything is subscribed and hands every batch to all subscribers.
 * The first poll only fetches a start cursor, so subscribers see changes made after they opened.
 * A failed poll is retried at the next interval; an expired cursor (410) starts over from a new
 * cursor and then tells the subscribers to resync, so nothing between the reload and the new
 * cursor is missed. Live push over SSE replaces this in phase 5.
 */
export class ChangeFeed implements ChangeSource {
	readonly #api: ChangesApi;
	readonly #scheduler: Scheduler;
	readonly #intervalMs: number;
	readonly #listeners = new Set<ChangeListener>();
	#cursor: string | null = null;
	#timer: unknown = null;
	#polling: Promise<void> | null = null;
	#resyncDue = false;
	/** Counts stops, so at most one polling loop runs. */
	#run = 0;

	constructor(api: ChangesApi, scheduler: Scheduler = browserScheduler, intervalMs = DEFAULT_POLL_INTERVAL_MS) {
		this.#api = api;
		this.#scheduler = scheduler;
		this.#intervalMs = intervalMs;
	}

	subscribe(listener: ChangeListener): () => void {
		this.#listeners.add(listener);
		if (this.#listeners.size === 1) void this.#tick();
		return () => {
			this.#listeners.delete(listener);
			if (this.#listeners.size === 0) this.#stop();
		};
	}

	/** Polls once now (also what each interval does); concurrent calls share one request. */
	poll(): Promise<void> {
		this.#polling ??= this.#pollOnce().finally(() => {
			this.#polling = null;
		});
		return this.#polling;
	}

	/** One step of the polling loop; a loop from before the last stop ends here. */
	async #tick(): Promise<void> {
		const run = this.#run;
		await this.poll();
		if (run === this.#run && this.#listeners.size > 0) {
			this.#timer = this.#scheduler.setTimeout(() => void this.#tick(), this.#intervalMs);
		}
	}

	async #pollOnce(): Promise<void> {
		try {
			if (this.#cursor === null) {
				await this.#start();
				return;
			}
			const list = await this.#api.listChanges(this.#cursor, CHANGE_PAGE_SIZE);
			this.#cursor = list.nextCursor;
			if (list.changes.length > 0) this.#emit({ changes: list.changes, resync: false });
		} catch (error) {
			if (!isExpiredCursor(error)) return;
			this.#cursor = null;
			this.#resyncDue = true;
			await this.#start().catch(() => undefined);
		}
	}

	/** Takes a cursor at the end of the feed; after an expired cursor, then asks for a resync. */
	async #start(): Promise<void> {
		this.#cursor = await this.#api.startCursor();
		if (!this.#resyncDue) return;
		this.#resyncDue = false;
		this.#emit({ changes: [], resync: true });
	}

	#emit(batch: ChangeBatch): void {
		for (const listener of [...this.#listeners]) listener(batch);
	}

	#stop(): void {
		this.#run += 1;
		if (this.#timer !== null) this.#scheduler.clearTimeout(this.#timer);
		this.#timer = null;
	}
}
