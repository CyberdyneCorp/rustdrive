import type { FileReader, FileSource, HttpRequest, HttpResponse, HttpStack } from 'tus-js-client';
import { CHUNK_MULTIPLE } from './TusUploadService';

/** A request the fake server received. */
export interface ReceivedRequest {
	method: string;
	url: string;
	headers: Record<string, string>;
	bodySize: number;
}

interface StoredUploadState {
	length: number;
	offset: number;
	metadata: string;
}

type Responder = (req: ReceivedRequest) => { status: number; headers?: Record<string, string>; body?: string } | 'network-error' | undefined;

/**
 * An in-memory tus 1.0 server behind tus-js-client's HttpStack interface. It enforces the
 * Rustdrive chunk rule (every chunk but the last is a multiple of 5 MiB) and records requests.
 */
export class FakeTusServer implements HttpStack {
	readonly requests: ReceivedRequest[] = [];
	readonly uploads = new Map<string, StoredUploadState>();
	/** Lets a test answer a request itself; return undefined to let the server handle it. */
	intercept: Responder = () => undefined;
	/** Lets a test hold a request before the server sees it. */
	gate: ((req: ReceivedRequest) => Promise<void>) | null = null;
	#next = 1;

	getName(): string {
		return 'FakeTusServer';
	}

	createRequest(method: string, url: string): HttpRequest {
		return new FakeRequest(this, method, url);
	}

	handle(req: ReceivedRequest): ReturnType<Responder> {
		this.requests.push(req);
		const intercepted = this.intercept(req);
		if (intercepted) return intercepted;
		const id = new URL(req.url).pathname.split('/').pop() ?? '';
		switch (req.method) {
			case 'POST':
				return this.#create(req);
			case 'HEAD':
				return this.#head(id);
			case 'PATCH':
				return this.#patch(id, req);
			case 'DELETE':
				return this.uploads.delete(id) ? { status: 204 } : { status: 404 };
			default:
				return { status: 405 };
		}
	}

	#create(req: ReceivedRequest) {
		const id = `u${this.#next++}`;
		this.uploads.set(id, { length: Number(req.headers['Upload-Length']), offset: 0, metadata: req.headers['Upload-Metadata'] ?? '' });
		return { status: 201, headers: { Location: `/v1/uploads/${id}` } };
	}

	#head(id: string) {
		const upload = this.uploads.get(id);
		if (!upload) return { status: 404 };
		return { status: 200, headers: { 'Upload-Offset': String(upload.offset), 'Upload-Length': String(upload.length) } };
	}

	#patch(id: string, req: ReceivedRequest) {
		const upload = this.uploads.get(id);
		if (!upload) return { status: 404 };
		if (Number(req.headers['Upload-Offset']) !== upload.offset) return { status: 409 };
		const last = upload.offset + req.bodySize === upload.length;
		if (!last && req.bodySize % CHUNK_MULTIPLE !== 0) return { status: 400 };
		upload.offset += req.bodySize;
		return { status: 204, headers: { 'Upload-Offset': String(upload.offset) } };
	}
}

class FakeRequest implements HttpRequest {
	readonly server: FakeTusServer;
	readonly method: string;
	readonly url: string;
	readonly #headers: Record<string, string> = {};
	#onProgress: (sent: number) => void = () => undefined;

	constructor(server: FakeTusServer, method: string, url: string) {
		this.server = server;
		this.method = method;
		this.url = url;
	}

	getMethod(): string {
		return this.method;
	}

	getURL(): string {
		return this.url;
	}

	setHeader(header: string, value: string): void {
		this.#headers[header] = value;
	}

	getHeader(header: string): string | undefined {
		return this.#headers[header];
	}

	setProgressHandler(handler: (bytesSent: number) => void): void {
		this.#onProgress = handler;
	}

	async send(body?: Blob | null): Promise<HttpResponse> {
		const req = { method: this.method, url: this.url, headers: { ...this.#headers }, bodySize: body?.size ?? 0 };
		await this.server.gate?.(req);
		const answer = this.server.handle(req);
		if (answer === 'network-error' || answer === undefined) throw new Error('network error');
		this.#onProgress(req.bodySize);
		return new FakeResponse(answer.status, answer.headers ?? {}, answer.body ?? '');
	}

	async abort(): Promise<void> {}

	getUnderlyingObject(): unknown {
		return null;
	}
}

class FakeResponse implements HttpResponse {
	readonly status: number;
	readonly headers: Record<string, string>;
	readonly body: string;

	constructor(status: number, headers: Record<string, string>, body: string) {
		this.status = status;
		this.headers = headers;
		this.body = body;
	}

	getStatus(): number {
		return this.status;
	}

	getHeader(header: string): string | undefined {
		const name = Object.keys(this.headers).find((key) => key.toLowerCase() === header.toLowerCase());
		return name === undefined ? undefined : this.headers[name];
	}

	getBody(): string {
		return this.body;
	}

	getUnderlyingObject(): unknown {
		return null;
	}
}

/** Reads Blobs and Files the way the browser build does, for tests that run in Node. */
export const blobFileReader: FileReader = {
	async openFile(input: Blob): Promise<FileSource> {
		return {
			size: input.size,
			slice: async (start, end) => ({ value: input.slice(start, end), done: end >= input.size }),
			close: () => undefined
		};
	}
};
