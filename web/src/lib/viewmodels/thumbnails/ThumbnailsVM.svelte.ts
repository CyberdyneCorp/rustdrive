import { SvelteMap } from 'svelte/reactivity';
import { ThumbnailRequests, type ThumbnailsDeps, type ThumbnailTarget } from './thumbnailRequests';

export { THUMBNAIL_CONCURRENCY, THUMBNAIL_RETRY_DELAYS_MS, type ThumbnailsDeps, type ThumbnailTarget } from './thumbnailRequests';

/**
 * The thumbnails of one folder (or one preview, or one public page). Tiles report when they come
 * near the screen (`show`) and leave it (`hide`); only shown tiles are asked for, at most
 * THUMBNAIL_CONCURRENCY at once, in the order they were shown. A thumbnail still being made (202)
 * is asked for again after 1, 2, 4 and 8 s, then the tile keeps its icon, as it does after any
 * failure: no error is shown. Pictures are `blob:` URLs, released by `reset` (leaving the
 * folder), by `fail` (a picture the browser could not decode) and when the file changes.
 */
export class ThumbnailsVM {
	readonly #urls = new SvelteMap<string, string>();
	readonly #requests: ThumbnailRequests;

	constructor(deps: ThumbnailsDeps) {
		this.#requests = new ThumbnailRequests(deps, (fileId, url) => {
			if (url === undefined) this.#urls.delete(fileId);
			else this.#urls.set(fileId, url);
		});
	}

	/** The loaded picture of a file, or undefined while it shows its icon. */
	url(fileId: string): string | undefined {
		return this.#urls.get(fileId);
	}

	/** The tile of `target` is on or near the screen. */
	show(target: ThumbnailTarget): void {
		this.#requests.show(target);
	}

	/** The tile left the screen: a request not started yet waits until it comes back. */
	hide(fileId: string): void {
		this.#requests.hide(fileId);
	}

	/** The picture did not decode: release it and keep the icon. */
	fail(fileId: string): void {
		this.#requests.fail(fileId);
	}

	/** Stops every request and wait, and releases every picture: the folder was left. */
	reset(): void {
		this.#requests.reset();
	}
}
