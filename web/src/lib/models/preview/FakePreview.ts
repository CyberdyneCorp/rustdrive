import { ApiError } from '../problem';
import { ContentTooLargeError, type FileContent, type ObjectUrls, type ReadOptions } from './content';
import type { PdfDocument, PdfLoader } from './pdf';

/**
 * File contents by id; an unknown id answers 404, as the download endpoint does, and content over
 * the read's limit rejects with ContentTooLargeError, as httpFileContent does.
 */
export class FakeFileContent implements FileContent {
	readonly contents = new Map<string, Blob>();
	readonly reads: string[] = [];

	set(fileId: string, content: string | Uint8Array, type = ''): void {
		this.contents.set(fileId, new Blob([content as BlobPart], { type }));
	}

	async read(fileId: string, { limit, signal }: ReadOptions): Promise<Blob> {
		this.reads.push(fileId);
		signal?.throwIfAborted();
		const content = this.contents.get(fileId);
		if (!content) throw new ApiError({ status: 404, code: 'not_found', title: 'Not found.' });
		if (content.size > limit) throw new ContentTooLargeError(limit);
		return content;
	}
}

/** Object URLs that record what was created and revoked. */
export class FakeObjectUrls implements ObjectUrls {
	readonly live = new Map<string, Blob>();
	readonly revoked: string[] = [];
	#next = 1;

	create(content: Blob): string {
		const url = `blob:fake/${this.#next++}`;
		this.live.set(url, content);
		return url;
	}

	revoke(url: string): void {
		this.live.delete(url);
		this.revoked.push(url);
	}
}

/** A PDF with `pageCount` pages whose renders are recorded instead of drawn. */
export class FakePdfDocument implements PdfDocument {
	readonly renders: number[] = [];
	/** Pages whose render rejects, as a page pdf.js cannot draw does. */
	readonly brokenPages = new Set<number>();
	readonly pageCount: number;
	destroyed = false;

	constructor(pageCount: number) {
		this.pageCount = pageCount;
	}

	async render(pageNumber: number): Promise<void> {
		this.renders.push(pageNumber);
		if (this.brokenPages.has(pageNumber)) throw new Error(`Page ${pageNumber} is broken.`);
	}

	async destroy(): Promise<void> {
		this.destroyed = true;
	}
}

/** A PdfLoader that opens bytes starting with `%PDF-` as a FakePdfDocument and rejects the rest. */
export function fakePdfLoader(pageCount = 3): PdfLoader & { opened: FakePdfDocument[] } {
	const opened: FakePdfDocument[] = [];
	const load = async (data: Uint8Array) => {
		if (new TextDecoder().decode(data.slice(0, 5)) !== '%PDF-') throw new Error('Invalid PDF structure.');
		const document = new FakePdfDocument(pageCount);
		opened.push(document);
		return document;
	};
	return Object.assign(load, { opened });
}
