import type { ObjectUrls } from '$lib/models/preview/content';
import type { ThumbnailAnswer, ThumbnailService } from '$lib/models/thumbnails/ThumbnailService';
import type { Timers } from '../ErrorPresenterVM.svelte';

/** Requests at once (thumbnails design TH14). */
export const THUMBNAIL_CONCURRENCY = 6;
/** While a thumbnail is being made, it is asked for again after these delays; then the icon stays. */
export const THUMBNAIL_RETRY_DELAYS_MS = [1_000, 2_000, 4_000, 8_000] as const;

/** What a tile knows about its file: a new modification time is a new picture. */
export interface ThumbnailTarget {
	id: string;
	hasThumbnail?: boolean;
	modifiedAt?: string;
}

export interface ThumbnailsDeps {
	service: ThumbnailService;
	objectUrls: ObjectUrls;
	timers?: Timers;
}

interface Entry {
	key: string;
	/** Retries used so far, an index into THUMBNAIL_RETRY_DELAYS_MS. */
	retries: number;
	abort?: AbortController;
	timer?: unknown;
	url?: string;
}

const browserTimers: Timers = {
	setTimeout: (callback, ms) => globalThis.setTimeout(callback, ms),
	clearTimeout: (handle) => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>)
};

function keyOf(target: ThumbnailTarget): string {
	return `${target.id}@${target.modifiedAt ?? ''}`;
}

/** Told when a file's picture appears (a `blob:` URL) or goes (undefined). */
export type PicturePublisher = (fileId: string, url: string | undefined) => void;

/**
 * The scheduling behind ThumbnailsVM, without reactive state: which files are shown, the queue,
 * the requests running, the waits and the `blob:` URLs. See ThumbnailsVM for the rules.
 */
export class ThumbnailRequests {
	readonly #publish: PicturePublisher;
	readonly #entries = new Map<string, Entry>();
	readonly #visible = new Set<string>();
	/** File ids waiting for a request slot, oldest first; hidden ones are skipped, not dropped. */
	#queue: string[] = [];
	readonly #inFlight = new Set<Entry>();
	readonly #deps: ThumbnailsDeps;
	readonly #timers: Timers;

	constructor(deps: ThumbnailsDeps, publish: PicturePublisher) {
		this.#deps = deps;
		this.#timers = deps.timers ?? browserTimers;
		this.#publish = publish;
	}

	/** The tile of `target` is on or near the screen. */
	show(target: ThumbnailTarget): void {
		if (!target.hasThumbnail) return;
		this.#visible.add(target.id);
		const key = keyOf(target);
		const entry = this.#entries.get(target.id);
		if (entry?.key !== key) {
			if (entry) this.#drop(target.id, entry);
			this.#entries.set(target.id, { key, retries: 0 });
			this.#queue.push(target.id);
		}
		this.#pump();
	}

	/** The tile left the screen: a request not started yet waits until it comes back. */
	hide(fileId: string): void {
		this.#visible.delete(fileId);
	}

	/** The picture did not decode: release it and keep the icon. */
	fail(fileId: string): void {
		const entry = this.#entries.get(fileId);
		if (!entry?.url) return;
		this.#release(fileId, entry);
	}

	/** Stops every request and wait, and releases every picture: the folder was left. */
	reset(): void {
		for (const [fileId, entry] of [...this.#entries]) this.#drop(fileId, entry);
		this.#visible.clear();
		this.#queue = [];
	}

	#pump(): void {
		while (this.#inFlight.size < THUMBNAIL_CONCURRENCY) {
			const fileId = this.#nextShown();
			const entry = fileId === undefined ? undefined : this.#entries.get(fileId);
			if (!fileId || !entry) return;
			void this.#ask(fileId, entry);
		}
	}

	#nextShown(): string | undefined {
		const index = this.#queue.findIndex((fileId) => this.#visible.has(fileId));
		return index < 0 ? undefined : this.#queue.splice(index, 1)[0];
	}

	async #ask(fileId: string, entry: Entry): Promise<void> {
		const abort = new AbortController();
		entry.abort = abort;
		this.#inFlight.add(entry);
		const answer = await this.#deps.service.fetch(fileId, abort.signal).catch((): ThumbnailAnswer => ({ kind: 'none' }));
		const current = this.#inFlight.delete(entry) && !abort.signal.aborted;
		entry.abort = undefined;
		if (current) this.#settle(fileId, entry, answer);
		this.#pump();
	}

	#settle(fileId: string, entry: Entry, answer: ThumbnailAnswer): void {
		if (answer.kind === 'pending') {
			this.#wait(fileId, entry);
			return;
		}
		if (answer.kind !== 'ready') return;
		entry.url = this.#deps.objectUrls.create(answer.picture);
		this.#publish(fileId, entry.url);
	}

	/** Asks again after the next delay, or gives up when they are used up. */
	#wait(fileId: string, entry: Entry): void {
		const delay = THUMBNAIL_RETRY_DELAYS_MS[entry.retries];
		if (delay === undefined) return;
		entry.retries += 1;
		entry.timer = this.#timers.setTimeout(() => {
			entry.timer = undefined;
			this.#queue.push(fileId);
			this.#pump();
		}, delay);
	}

	#release(fileId: string, entry: Entry): void {
		if (entry.url) this.#deps.objectUrls.revoke(entry.url);
		entry.url = undefined;
		this.#publish(fileId, undefined);
	}

	#drop(fileId: string, entry: Entry): void {
		entry.abort?.abort();
		this.#inFlight.delete(entry);
		if (entry.timer !== undefined) this.#timers.clearTimeout(entry.timer);
		this.#release(fileId, entry);
		this.#entries.delete(fileId);
		this.#queue = this.#queue.filter((queued) => queued !== fileId);
	}
}
