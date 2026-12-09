import { ApiError } from '../problem';
import type { Change, ChangeList, ChangesApi } from './ChangesApi';

const encoder = new TextEncoder();

function expired(): ApiError {
	return new ApiError({ status: 410, code: 'cursor_expired', title: 'Cursor expired' });
}

/** A feed of numbered events; cursor `cN` means "after event N". */
export class FakeChangesApi implements ChangesApi {
	readonly events: Change[] = [];
	readonly requests: string[] = [];
	expiredBefore = 0;
	failWith: unknown = null;

	async startCursor(): Promise<string> {
		this.requests.push('start');
		return `c${this.events.length}`;
	}

	async listChanges(cursor: string): Promise<ChangeList> {
		this.requests.push(cursor);
		if (this.failWith) throw this.failWith;
		const after = Number(cursor.slice(1));
		if (after < this.expiredBefore) throw expired();
		return {
			changes: this.events.slice(after),
			nextCursor: `c${this.events.length}`,
			upToDate: true
		};
	}
}

/** Event number `n` (1-based) as one `text/event-stream` message. */
function frame(n: number, change: Change): string {
	return `id: c${n}\ndata: ${JSON.stringify(change)}\n\n`;
}

/**
 * The same feed with the live stream: each `watch` opens one stream and first sends the events
 * after its cursor, `commit` appends an event and sends it on the open stream as `id: cN`, and
 * `refuse` scripts connections that fail.
 */
export class FakeLiveChangesApi extends FakeChangesApi {
	/** The cursor of every `watch` call, in order. */
	readonly watches: string[] = [];
	/** Errors the next `watch` calls reject with, one per call. */
	refuse: unknown[] = [];
	/** How many of the next streams open and then close at once, sending nothing. */
	closeAtOnce = 0;
	/** The consistency tokens handed back by the feed, in order. */
	readonly consistency: string[] = [];
	#stream: ReadableStreamDefaultController<Uint8Array> | null = null;

	/** Whether a stream is open. */
	get open(): boolean {
		return this.#stream !== null;
	}

	async watch(cursor: string, signal: AbortSignal): Promise<ReadableStream<Uint8Array>> {
		this.watches.push(cursor);
		const refusal = this.refuse.shift();
		if (refusal !== undefined) throw refusal;
		if (Number(cursor.slice(1)) < this.expiredBefore) throw expired();
		if (this.closeAtOnce > 0) {
			this.closeAtOnce -= 1;
			return new ReadableStream<Uint8Array>({ start: (controller) => controller.close() });
		}
		return new ReadableStream<Uint8Array>({
			start: (controller) => {
				this.#stream = controller;
				controller.enqueue(encoder.encode('retry: 2000\n\n'));
				// The backlog after `cursor` comes first, in one chunk, as the server sends it.
				const after = Number(cursor.slice(1));
				const backlog = this.events.slice(after).map((change, i) => frame(after + i + 1, change));
				if (backlog.length > 0) controller.enqueue(encoder.encode(backlog.join('')));
				signal.addEventListener('abort', () => {
					if (this.#stream === controller) this.#stream = null;
					controller.error(new DOMException('The stream was aborted.', 'AbortError'));
				});
			}
		});
	}

	observeConsistency(token: string): void {
		this.consistency.push(token);
	}

	/** Appends an event and sends it on the open stream, if any. */
	commit(change: Change): void {
		this.events.push(change);
		this.send(frame(this.events.length, change));
	}

	/** Sends raw `text/event-stream` text on the open stream, if any. */
	send(text: string): void {
		this.#stream?.enqueue(encoder.encode(text));
	}

	/** The server closes the open stream, as it does after `changes.watch_max_seconds`. */
	end(): void {
		this.#stream?.close();
		this.#stream = null;
	}
}
