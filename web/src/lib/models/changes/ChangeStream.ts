/**
 * The reading half of the live change stream (`GET /v1/changes/watch`, `text/event-stream`).
 * `EventSource` cannot send an `Authorization` header, so the app reads the stream with `fetch`
 * and parses the server-sent events here. `ChangeFeed` owns the connection.
 */

/** One dispatched server-sent event. */
export interface SseMessage {
	/** The last `id` field seen so far (the event's cursor), or null before any. */
	id: string | null;
	/** The `data` lines, joined with newlines. */
	data: string;
}

/**
 * An incremental parser of the `text/event-stream` format (WHATWG HTML, "server-sent events"):
 * `data`, `id` and `retry` fields, `:` comments, any line ending. Unnamed events only, as the
 * server sends; an `event` field is ignored.
 */
export class SseParser {
	/** The last `retry` field, in milliseconds, or null before any. */
	retryMs: number | null = null;
	/**
	 * The last consistency token, from a `: consistency <token>` comment (`e{epoch}:{lsn}`), or
	 * null before any.
	 * A server with a read replica sends one before each batch of changes (docs/api/conventions.md).
	 */
	consistency: string | null = null;
	#lastEventId: string | null = null;
	#buffer = '';
	#data: string[] = [];

	/** Feeds decoded text; returns the events it completed. */
	push(text: string): SseMessage[] {
		this.#buffer += text;
		// A trailing "\r" may be the first half of "\r\n": keep it until the next chunk.
		const complete = this.#buffer.endsWith('\r') ? this.#buffer.length - 1 : this.#buffer.length;
		const lines = this.#buffer.slice(0, complete).split(/\r\n|\r|\n/);
		this.#buffer = (lines.pop() ?? '') + this.#buffer.slice(complete);
		const messages: SseMessage[] = [];
		for (const line of lines) {
			const message = this.#line(line);
			if (message) messages.push(message);
		}
		return messages;
	}

	#line(line: string): SseMessage | null {
		if (line === '') return this.#dispatch();
		if (line.startsWith(':')) {
			this.#comment(line.slice(1).replace(/^ /, ''));
			return null;
		}
		const colon = line.indexOf(':');
		const field = colon < 0 ? line : line.slice(0, colon);
		const value = colon < 0 ? '' : line.slice(colon + 1).replace(/^ /, '');
		this.#field(field, value);
		return null;
	}

	#field(field: string, value: string): void {
		if (field === 'data') this.#data.push(value);
		else if (field === 'id' && !value.includes('\0')) this.#lastEventId = value;
		else if (field === 'retry' && /^\d+$/.test(value)) this.retryMs = Number(value);
	}

	#comment(text: string): void {
		const token = /^consistency (\S+)$/.exec(text)?.[1];
		if (token !== undefined) this.consistency = token;
	}

	#dispatch(): SseMessage | null {
		if (this.#data.length === 0) return null;
		const message = { id: this.#lastEventId, data: this.#data.join('\n') };
		this.#data = [];
		return message;
	}
}

/**
 * Reads `body` to its end, handing the events of each chunk to `onChunk` (an empty list for a
 * chunk that completed none, such as a keep-alive comment). Rejects when the stream errors, for
 * example when its request is aborted.
 */
export async function readEventStream(
	body: ReadableStream<Uint8Array>,
	parser: SseParser,
	onChunk: (messages: SseMessage[]) => void
): Promise<void> {
	const reader = body.getReader();
	const decoder = new TextDecoder();
	for (;;) {
		const { done, value } = await reader.read();
		if (done) return;
		onChunk(parser.push(decoder.decode(value, { stream: true })));
	}
}
