import type { FileRequestUpload, PublicFileRequest, UploadReceipt } from '$lib/api/public';
import { ApiError } from '../problem';
import type { FileRequestUploads } from './fileRequestUploads';

export interface ReceivedUpload extends FileRequestUpload {
	token: string;
	size: number;
}

/**
 * A file request answered in memory. `requireSignIn` makes it answer 401 like the server does to
 * an anonymous caller; `failNext` fails the next uploads in order; `hold` keeps uploads pending
 * until `release`.
 */
export class FakeFileRequestUploads implements FileRequestUploads {
	request: PublicFileRequest = { title: 'Tax documents', requireSignIn: false, allowedMimeTypes: [] };
	/** Answers 401 to `open` and `upload`, as for an anonymous caller of a sign-in request. */
	unauthenticated = false;
	readonly received: ReceivedUpload[] = [];
	readonly failNext: unknown[] = [];
	readonly opened: string[] = [];
	hold = false;
	#waiting: Array<() => void> = [];
	#next = 1;

	async open(token: string): Promise<PublicFileRequest> {
		this.opened.push(token);
		if (this.unauthenticated) throw new ApiError({ status: 401, code: 'unauthenticated', title: 'Sign in.' });
		return this.request;
	}

	async upload(token: string, upload: FileRequestUpload, body: Blob): Promise<UploadReceipt> {
		if (this.hold) await new Promise<void>((resolve) => this.#waiting.push(resolve));
		if (this.unauthenticated) throw new ApiError({ status: 401, code: 'unauthenticated', title: 'Sign in.' });
		const failure = this.failNext.shift();
		if (failure !== undefined) throw failure;
		this.received.push({ token, ...upload, size: body.size });
		return { id: `receipt-${this.#next++}`, size: body.size, receivedAt: '2026-12-04T10:00:00Z' };
	}

	/** Lets the held uploads go on. */
	release(): void {
		this.hold = false;
		for (const resolve of this.#waiting.splice(0)) resolve();
	}
}
