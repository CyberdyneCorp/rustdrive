import { segment } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';

/** The content is over the byte limit the preview asked for; nothing past it was kept. */
export class ContentTooLargeError extends Error {
	override name = 'ContentTooLargeError';
	readonly limit: number;

	constructor(limit: number) {
		super(`The content is larger than ${limit} bytes.`);
		this.limit = limit;
	}
}

export interface ReadOptions {
	/** The most bytes to read; more rejects with ContentTooLargeError. */
	limit: number;
	signal?: AbortSignal;
}

/** Reads a file's current content for a preview. Failures reject with ApiError. */
export interface FileContent {
	read(fileId: string, options: ReadOptions): Promise<Blob>;
}

/**
 * FileContent over the streamed download endpoint, the same one downloads use. The limit is
 * checked against Content-Length first and then against the bytes received, so a version larger
 * than the one the preview was sized for is never buffered past the limit.
 */
export function httpFileContent(api: ApiFetch): FileContent {
	return {
		async read(fileId, { limit, signal }) {
			const response = await api(`/v1/files/${segment(fileId)}/content`, { signal });
			if (Number(response.headers.get('Content-Length')) > limit) {
				await response.body?.cancel();
				throw new ContentTooLargeError(limit);
			}
			return readCapped(response, limit);
		}
	};
}

async function readCapped(response: Response, limit: number): Promise<Blob> {
	const type = response.headers.get('Content-Type') ?? '';
	if (!response.body) return new Blob([], { type });
	const reader = response.body.getReader();
	const chunks: Uint8Array<ArrayBuffer>[] = [];
	let received = 0;
	for (;;) {
		const { done, value } = await reader.read();
		if (done) return new Blob(chunks, { type });
		received += value.byteLength;
		if (received > limit) {
			await reader.cancel();
			throw new ContentTooLargeError(limit);
		}
		chunks.push(value);
	}
}

/** Object URLs for downloaded content (`blob:`), which the CSP allows for images and media. */
export interface ObjectUrls {
	create(content: Blob): string;
	revoke(url: string): void;
}

export const browserObjectUrls: ObjectUrls = {
	create: (content) => URL.createObjectURL(content),
	revoke: (url) => URL.revokeObjectURL(url)
};
