import type { ThumbnailAnswer, ThumbnailService } from './ThumbnailService';

interface Request {
	fileId: string;
	signal: AbortSignal;
	settle: (answer: ThumbnailAnswer | Error) => void;
}

/**
 * Thumbnails for view-model tests. A file with scripted answers gets the next one at once;
 * otherwise the request stays open until the test settles it, so the test sees what runs at
 * the same time and what a reset aborts.
 */
export class FakeThumbnailService implements ThumbnailService {
	/** Answers given in order, per file; an Error rejects. */
	readonly script = new Map<string, Array<ThumbnailAnswer | Error>>();
	/** Every request, by file id, in order. */
	readonly calls: string[] = [];
	/** Requests not answered yet. */
	readonly open: Request[] = [];

	/** Answers every request for `fileId` with a picture. */
	ready(fileId: string): void {
		this.script.set(fileId, [picture(fileId)]);
	}

	fetch(fileId: string, signal: AbortSignal): Promise<ThumbnailAnswer> {
		this.calls.push(fileId);
		const scripted = this.script.get(fileId);
		const next = scripted && scripted.length > 1 ? scripted.shift() : scripted?.[0];
		if (next) return next instanceof Error ? Promise.reject(next) : Promise.resolve(next);
		return new Promise((resolve, reject) => {
			const request: Request = {
				fileId,
				signal,
				settle: (answer) => (answer instanceof Error ? reject(answer) : resolve(answer))
			};
			this.open.push(request);
		});
	}

	/** The open requests' file ids. */
	get running(): string[] {
		return this.open.map((request) => request.fileId);
	}

	/** Answers the open request for `fileId`. */
	settle(fileId: string, answer: ThumbnailAnswer | Error): void {
		const index = this.open.findIndex((request) => request.fileId === fileId);
		if (index < 0) throw new Error(`no open thumbnail request for ${fileId}`);
		const [request] = this.open.splice(index, 1);
		request!.settle(answer);
	}

	/** The file ids whose open request was aborted. */
	get aborted(): string[] {
		return this.open.filter((request) => request.signal.aborted).map((request) => request.fileId);
	}
}

/** A picture answer whose bytes name the file. */
export function picture(fileId: string): ThumbnailAnswer {
	return { kind: 'ready', picture: new Blob([`jpeg of ${fileId}`], { type: 'image/jpeg' }) };
}
