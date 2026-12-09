import { describe, expect, it } from 'vitest';
import { readEventStream, SseParser, type SseMessage } from './ChangeStream';

function streamOf(chunks: string[]): ReadableStream<Uint8Array> {
	const encoder = new TextEncoder();
	return new ReadableStream({
		start(controller) {
			for (const chunk of chunks) controller.enqueue(encoder.encode(chunk));
			controller.close();
		}
	});
}

describe('SseParser', () => {
	it('dispatches each message at its blank line with the last id seen', () => {
		const parser = new SseParser();
		expect(parser.push('retry: 2000\n\nid: c1\ndata: {"a":1}\n\n')).toEqual([{ id: 'c1', data: '{"a":1}' }]);
		expect(parser.retryMs).toBe(2000);
		// A message without its own id keeps the last one, as EventSource does.
		expect(parser.push('data: x\n\n')).toEqual([{ id: 'c1', data: 'x' }]);
	});

	it('joins data lines and ignores comments, unknown fields and an event name', () => {
		const parser = new SseParser();
		const messages = parser.push(': keep-alive\nevent: other\nfoo: bar\ndata: one\ndata:two\ndata\n\n');
		expect(messages).toEqual([{ id: null, data: 'one\ntwo\n' }]);
	});

	it('keeps the last consistency token comment and ignores other comments', () => {
		const parser = new SseParser();
		expect(parser.consistency).toBeNull();
		parser.push(': consistency 0/7\nid: c1\ndata: x\n\n');
		expect(parser.consistency).toBe('0/7');
		parser.push(':\n: consistency\n: other 1/1\n\n');
		expect(parser.consistency).toBe('0/7');
		parser.push(':consistency 1/A\n\n');
		expect(parser.consistency).toBe('1/A');
	});

	it('assembles messages split across chunks, whatever the line ending', () => {
		const parser = new SseParser();
		const all: SseMessage[] = [];
		for (const chunk of ['id: c', '2\r', '\ndata: {"b"', ':2}\r\n\r', '\nid: c3\rdata: z\r\r\n']) {
			all.push(...parser.push(chunk));
		}
		expect(all).toEqual([
			{ id: 'c2', data: '{"b":2}' },
			{ id: 'c3', data: 'z' }
		]);
	});

	it('drops a message with no data and rejects a malformed retry or an id with NUL', () => {
		const parser = new SseParser();
		expect(parser.push('id: c4\n\nretry: soon\nid: bad\0id\n\ndata: y\n\n')).toEqual([{ id: 'c4', data: 'y' }]);
		expect(parser.retryMs).toBeNull();
	});
});

describe('readEventStream', () => {
	it('hands the messages of every chunk, also of chunks that complete none', async () => {
		const chunks: SseMessage[][] = [];
		await readEventStream(streamOf([': ping\n\n', 'id: c1\ndata: a\n\nid: c2\ndata: b\n\n']), new SseParser(), (m) => chunks.push(m));
		expect(chunks).toEqual([[], [{ id: 'c1', data: 'a' }, { id: 'c2', data: 'b' }]]);
	});

	it('decodes a character split between chunks', async () => {
		const bytes = new TextEncoder().encode('data: é\n\n');
		const body = new ReadableStream<Uint8Array>({
			start(controller) {
				controller.enqueue(bytes.slice(0, 7));
				controller.enqueue(bytes.slice(7));
				controller.close();
			}
		});
		const messages: SseMessage[] = [];
		await readEventStream(body, new SseParser(), (m) => messages.push(...m));
		expect(messages).toEqual([{ id: null, data: 'é' }]);
	});
});
