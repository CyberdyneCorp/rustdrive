import { LINK_PASSWORD_HEADER, type PublicApiClient, type PublicShare } from '$lib/api/public';
import type { Schema } from '$lib/api/generated';
import type { SaveFile } from '$lib/models/drive/download';
import { withQuery } from '$lib/models/drive/request';
import { browserObjectUrls, type ObjectUrls } from '$lib/models/preview/content';
import { ApiError } from '$lib/models/problem';
import { publicThumbnails } from '$lib/models/thumbnails/ThumbnailService';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { ThumbnailsVM } from '../thumbnails/ThumbnailsVM.svelte';

export type PublicNode = Schema<'PublicNode'>;

export interface PublicLinkDeps {
	api: Pick<PublicApiClient, 'shareLink' | 'request'>;
	save: SaveFile;
	/** For the thumbnails' `blob:` URLs; the browser's by default. */
	objectUrls?: ObjectUrls;
	timers?: Timers;
}

/** A password-protected link answers 401 `password_required` until the right password is sent. */
function isPasswordRequired(error: unknown): boolean {
	return error instanceof ApiError && error.status === 401;
}

/** The link expired, was revoked or used up its downloads. */
function isGone(error: unknown): boolean {
	return error instanceof ApiError && error.status === 410;
}

/**
 * The page behind `/s/{token}`: the linked file, or the linked folder's contents with navigation
 * inside it. A password-protected link shows nothing but the password prompt until the password
 * is accepted; the password is then sent with every request of the page. Downloads go through the
 * link while its download cap allows. Failures to load the page (unknown 404, gone 410,
 * rate-limited 429) are in `errors`, which the public page frame presents instead of the page.
 * Failures of a download or of "Load more" are in `actions`, shown inside the page so the listing
 * stays; only a 410 there (the link is gone) moves to `errors`.
 *
 * Files with a thumbnail show it, through the link and with its password, on a link without a
 * download cap (thumbnails design TH10); a view is not a download. Opening another folder stops
 * the requests of the one left and releases its pictures.
 */
export class PublicLinkVM {
	share = $state<PublicShare | null>(null);
	children = $state<PublicNode[]>([]);
	nextPageToken = $state<string | undefined>(undefined);
	/** The folders from the linked one down to the one shown; empty for a linked file. */
	path = $state<PublicNode[]>([]);
	passwordRequired = $state(false);
	/** The last password sent was not accepted. */
	passwordRejected = $state(false);
	readonly errors: ErrorPresenterVM;
	readonly actions: ErrorPresenterVM;
	readonly thumbnails: ThumbnailsVM;
	readonly #deps: PublicLinkDeps;
	#token = '';
	#password: string | undefined;

	constructor(deps: PublicLinkDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
		this.actions = new ErrorPresenterVM(deps.timers);
		const link = { token: () => this.#token, password: () => this.#password };
		this.thumbnails = new ThumbnailsVM({
			service: publicThumbnails((...args) => deps.api.request(...args), link),
			objectUrls: deps.objectUrls ?? browserObjectUrls,
			timers: deps.timers
		});
	}

	/** True once there is something to show: the node, or the password prompt. */
	get ready(): boolean {
		return this.share !== null || this.passwordRequired;
	}

	/** Downloads are allowed until the link's cap is used up. */
	get canDownload(): boolean {
		const left = this.share?.downloadsLeft;
		return left === undefined || left === null || left > 0;
	}

	/** A link with a download cap shows icons only: a thumbnail would be a copy that is not counted. */
	get showsThumbnails(): boolean {
		const left = this.share?.downloadsLeft;
		return this.share !== null && (left === undefined || left === null);
	}

	/** Releases the pictures; for leaving the page. */
	close(): void {
		this.thumbnails.reset();
	}

	async open(token: string): Promise<void> {
		this.#token = token;
		await this.#load([]);
	}

	/** Sends the link's password; a wrong one leaves the prompt up with `passwordRejected`. */
	async submitPassword(password: string): Promise<void> {
		if (password === '') return;
		this.#password = password;
		await this.#load([]);
		this.passwordRejected = this.passwordRequired;
	}

	/** Opens a folder of the listing. */
	async openFolder(node: PublicNode): Promise<void> {
		await this.#load([...this.path, node]);
	}

	/** Goes back up to `path[index]`. */
	async openAncestor(index: number): Promise<void> {
		await this.#load(this.path.slice(0, index + 1));
	}

	async loadMore(): Promise<void> {
		const pageToken = this.nextPageToken;
		const node = this.share?.node;
		if (!pageToken || !node) return;
		await this.#act(async () => {
			const page = await this.#deps.api.shareLink(this.#token, { nodeId: node.id, pageToken, password: this.#password });
			this.children = [...this.children, ...page.children];
			this.nextPageToken = page.nextPageToken ?? undefined;
		});
	}

	async download(node: PublicNode): Promise<void> {
		if (!this.canDownload) return;
		await this.#act(async () => {
			const headers: Record<string, string> = this.#password ? { [LINK_PASSWORD_HEADER]: this.#password } : {};
			const response = await this.#deps.api.request('s', this.#token, withQuery('/content', { nodeId: node.id }), { headers });
			this.#deps.save(await response.blob(), node.name);
			this.#countDownload();
		});
	}

	/** Runs a command on the page; a gone link replaces the page with the failure frame. */
	async #act(action: () => Promise<void>): Promise<void> {
		await this.actions.run(async () => {
			try {
				await action();
			} catch (error) {
				if (!isGone(error)) throw error;
				this.actions.dismiss();
				await this.errors.run(() => Promise.reject(error));
			}
		});
	}

	/** Loads the node at the end of `path` (the linked node when empty). */
	async #load(path: PublicNode[]): Promise<void> {
		const nodeId = path.at(-1)?.id;
		this.thumbnails.reset();
		await this.errors.run(async () => {
			try {
				const share = await this.#deps.api.shareLink(this.#token, { nodeId, password: this.#password });
				this.#show(share, path);
			} catch (error) {
				if (!isPasswordRequired(error)) throw error;
				this.#lock();
			}
		});
	}

	#show(share: PublicShare, path: PublicNode[]): void {
		this.share = share;
		this.children = share.children;
		this.nextPageToken = share.nextPageToken ?? undefined;
		// The first load of a linked folder starts the path at it.
		this.path = path.length > 0 || share.node.kind !== 'folder' ? path : [share.node];
		this.passwordRequired = false;
	}

	/** Shows the prompt and nothing of the node. */
	#lock(): void {
		this.passwordRequired = true;
		this.share = null;
		this.children = [];
		this.path = [];
	}

	#countDownload(): void {
		const share = this.share;
		if (share && typeof share.downloadsLeft === 'number') {
			this.share = { ...share, downloadsLeft: Math.max(0, share.downloadsLeft - 1) };
		}
	}
}
