import { ApiError } from '../problem';
import type { Change, ChangesApi } from './ChangesApi';
import { readEventStream, SseParser, type SseMessage } from './ChangeStream';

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
/** Wait before reconnecting the stream until the server sends its own `retry`. */
export const DEFAULT_RETRY_MS = 2_000;
/** Connections in a row that fail to open before the feed falls back to polling. */
export const MAX_FAILED_CONNECTIONS = 3;

/**
 * How one stream connection ended: it delivered something, its cursor had expired, it failed
 * (refused, or ended before sending anything), or the server has no stream (404, 501).
 */
type ConnectionOutcome = 'ended' | 'expired' | 'failed' | 'unsupported';

const browserScheduler: Scheduler = {
	setTimeout: (callback, ms) => globalThis.setTimeout(callback, ms),
	clearTimeout: (handle) => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>)
};

function isExpiredCursor(error: unknown): boolean {
	return error instanceof ApiError && error.status === 410;
}

function isUnsupported(error: unknown): boolean {
	return error instanceof ApiError && (error.status === 404 || error.status === 501);
}

/**
 * Follows the change feed while anything is subscribed and hands every batch to all subscribers.
 * It first takes a start cursor, so subscribers see changes made after they opened.
 *
 * When the API offers the live stream (`ChangesApi.watch`) the feed reads it, each chunk of
 * messages one batch, and moves its cursor with every message `id`. A stream the server closes is
 * reopened from the last cursor after the server's `retry` delay (or a refusal's `Retry-After`).
 * After three connections in a row that fail (refused, or closed before sending anything) it falls
 * back to polling from the same cursor until the last subscriber leaves. A server without the
 * stream (404, 501) makes it poll at once, and for as long as the feed lives.
 * Polling fetches a page per interval and retries a failed poll at the next one.
 *
 * Either way an expired cursor (410) starts over from a new cursor and then tells the subscribers
 * to resync, so nothing between the reload and the new cursor is missed.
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
	/** Counts stops, so at most one polling or streaming loop runs. */
	#run = 0;
	#streaming: boolean;
	#failedConnections = 0;
	#retryMs = DEFAULT_RETRY_MS;
	/** The `Retry-After` of the last refused connection, for the next attempt only. */
	#retryAfterMs: number | null = null;
	#streamUnsupported = false;
	#connection: AbortController | null = null;

	constructor(api: ChangesApi, scheduler: Scheduler = browserScheduler, intervalMs = DEFAULT_POLL_INTERVAL_MS) {
		this.#api = api;
		this.#scheduler = scheduler;
		this.#intervalMs = intervalMs;
		this.#streaming = this.#offersStream();
	}

	/** `stream` while reading the live stream (or about to), `poll` once polling. */
	get transport(): 'stream' | 'poll' {
		return this.#streaming ? 'stream' : 'poll';
	}

	subscribe(listener: ChangeListener): () => void {
		this.#listeners.add(listener);
		if (this.#listeners.size === 1) this.#begin();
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

	#begin(): void {
		if (this.#streaming) void this.#connect(this.#run);
		else void this.#tick();
	}

	/** One connection of the streaming loop, then the next one or the fallback to polling. */
	async #connect(run: number): Promise<void> {
		const outcome = await this.#readStream(run);
		if (run !== this.#run) return;
		this.#streamUnsupported ||= outcome === 'unsupported';
		if (outcome !== 'failed') this.#failedConnections = 0;
		if (outcome === 'unsupported' || (outcome === 'failed' && ++this.#failedConnections >= MAX_FAILED_CONNECTIONS)) {
			this.#streaming = false;
			void this.#tick();
			return;
		}
		const delay = outcome === 'expired' ? 0 : (this.#retryAfterMs ?? this.#retryMs);
		this.#timer = this.#scheduler.setTimeout(() => void this.#connect(run), delay);
	}

	async #readStream(run: number): Promise<ConnectionOutcome> {
		const connection = new AbortController();
		this.#connection = connection;
		this.#retryAfterMs = null;
		let heard = false;
		try {
			if (this.#cursor === null) await this.#start();
			const body = await this.#api.watch!(this.#cursor!, connection.signal);
			const parser = new SseParser();
			await readEventStream(body, parser, (messages) => {
				heard = this.#receive(run, parser, messages) || heard;
			});
		} catch (error) {
			if (!heard) return this.#refused(error);
		}
		return heard ? 'ended' : 'failed';
	}

	/** Classifies a connection that failed before the server sent anything. */
	#refused(error: unknown): ConnectionOutcome {
		if (isUnsupported(error)) return 'unsupported';
		if (!isExpiredCursor(error)) {
			const seconds = error instanceof ApiError ? error.retryAfterSeconds : undefined;
			this.#retryAfterMs = seconds === undefined ? null : seconds * 1000;
			return 'failed';
		}
		this.#cursor = null;
		this.#resyncDue = true;
		return 'expired';
	}

	/** Handles one chunk of the stream; returns whether it carried a `retry` or any message. */
	#receive(run: number, parser: SseParser, messages: SseMessage[]): boolean {
		if (run !== this.#run) return false;
		this.#retryMs = parser.retryMs ?? this.#retryMs;
		if (messages.length === 0) return parser.retryMs !== null;
		const changes = messages.map((message) => JSON.parse(message.data) as Change);
		this.#cursor = messages.at(-1)!.id ?? this.#cursor;
		// Before the subscribers reload anything: their reads must see these changes.
		if (parser.consistency !== null) this.#api.observeConsistency?.(parser.consistency);
		this.#emit({ changes, resync: false });
		return true;
	}

	#offersStream(): boolean {
		return this.#api.watch !== undefined && !this.#streamUnsupported;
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
		this.#connection?.abort();
		this.#connection = null;
		this.#streaming = this.#offersStream();
		this.#failedConnections = 0;
		if (this.#timer !== null) this.#scheduler.clearTimeout(this.#timer);
		this.#timer = null;
	}
}
