import type { ChangeBatch, ChangeSource } from '$lib/models/changes/ChangeFeed';
import type { DriveApi } from '$lib/models/drive/DriveApi';
import type { Downloader } from '$lib/models/drive/download';
import type { DriveFile } from '$lib/models/drive/types';
import { ContentTooLargeError, type FileContent, type ObjectUrls } from '$lib/models/preview/content';
import { renderMarkdown, type SafeMarkdownHtml } from '$lib/models/preview/markdown';
import type { PdfDocument, PdfLoader } from '$lib/models/preview/pdf';
import { PREVIEW_LIMITS, previewType, type PreviewType } from '$lib/models/preview/previewType';
import { ApiError } from '$lib/models/problem';
import type { ThumbnailService } from '$lib/models/thumbnails/ThumbnailService';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { ThumbnailsVM } from '../thumbnails/ThumbnailsVM.svelte';

/** Why a file shows its details and a download action instead of a preview. */
export type NoPreviewReason = 'unsupported' | 'tooLarge' | 'unreadable';

/** What the preview shows once the file is loaded. */
export type PreviewContent =
	| { kind: 'image'; url: string }
	| { kind: 'audio'; url: string }
	| { kind: 'video'; url: string }
	| { kind: 'text'; text: string }
	| { kind: 'markdown'; html: SafeMarkdownHtml }
	| { kind: 'pdf'; document: PdfDocument }
	| { kind: 'none'; reason: NoPreviewReason };

/** Without a thumbnail service, files show no thumbnail. */
const NO_THUMBNAILS: ThumbnailService = { fetch: async () => ({ kind: 'none' }) };

/** Changes to the shown file that replace its content: a new version, or a restored one. */
const CONTENT_CHANGES = new Set(['version.created']);
/** Changes to the shown file's details (name, place, trash), which leave the content as it is. */
const DETAIL_CHANGES = new Set(['file.renamed', 'file.moved', 'file.updated', 'file.trashed', 'file.restored', 'file.deleted']);

/** PDF pages render at 1.5x, times the device's pixel density so they stay sharp when scaled down. */
const pdfScale = () => 1.5 * (globalThis.devicePixelRatio || 1);

function isNotFound(error: unknown): boolean {
	return error instanceof ApiError && error.status === 404;
}

export interface PreviewDeps {
	files: Pick<DriveApi, 'getFile'>;
	content: FileContent;
	downloader: Downloader;
	objectUrls: ObjectUrls;
	loadPdf: PdfLoader;
	/** The file's thumbnail, shown while the original loads and when it is too large. */
	thumbnails?: ThumbnailService;
	renderMarkdown?: (source: string) => SafeMarkdownHtml;
	timers?: Timers;
}

/**
 * One file's preview. The content comes from the download endpoint; its type decides the view
 * (`previewType`): images, audio and video as object URLs of a re-typed Blob, text as text,
 * Markdown as HTML without raw HTML, PDF through pdf.js. HTML, SVG and unknown types are never
 * previewed. A file with a thumbnail shows it while the original loads, and keeps it when the
 * original is too large to preview. `close` (or opening another file) releases the object URLs
 * and the PDF.
 *
 * Followed changes reload the content only for a new version; details changes (rename, move,
 * trash) refresh the file's details, and everything else (stars, shares, metadata, annotations,
 * comments) is left to the view models that show it.
 */
export class PreviewVM {
	file = $state<DriveFile | null>(null);
	/** Null while loading, and after a failure or close. */
	content = $state<PreviewContent | null>(null);
	notFound = $state(false);
	/** True while the latest `open` runs; a superseded one does not clear it. */
	loading = $state(false);
	/** The PDF page shown, 1-based. */
	page = $state(1);
	/** The latest render of the PDF page failed. */
	pageFailed = $state(false);
	readonly errors: ErrorPresenterVM;
	readonly #deps: PreviewDeps;
	readonly #thumbnails: ThumbnailsVM;
	readonly #render: (source: string) => SafeMarkdownHtml;
	/** Counts opens and closes, so a superseded load drops its result. */
	#generation = 0;
	#abort: AbortController | null = null;
	/** Counts page renders, so only the latest one reports a failure. */
	#renders = 0;

	constructor(deps: PreviewDeps) {
		this.#deps = deps;
		this.#render = deps.renderMarkdown ?? renderMarkdown;
		this.errors = new ErrorPresenterVM(deps.timers);
		this.#thumbnails = new ThumbnailsVM({
			service: deps.thumbnails ?? NO_THUMBNAILS,
			objectUrls: deps.objectUrls,
			timers: deps.timers
		});
	}

	/** The thumbnail of the shown file, once it is loaded. */
	get thumbnail(): string | undefined {
		return this.file ? this.#thumbnails.url(this.file.id) : undefined;
	}

	/** The thumbnail did not decode; the preview goes on without it. */
	dropThumbnail(): void {
		if (this.file) this.#thumbnails.fail(this.file.id);
	}

	get pageCount(): number {
		return this.content?.kind === 'pdf' ? this.content.document.pageCount : 0;
	}

	get canPreviousPage(): boolean {
		return this.page > 1;
	}

	get canNextPage(): boolean {
		return this.page < this.pageCount;
	}

	async open(fileId: string): Promise<void> {
		const generation = this.#reset();
		if (this.file?.id !== fileId) this.file = null;
		const abort = new AbortController();
		this.#abort = abort;
		const current = () => generation === this.#generation;
		this.loading = true;
		await this.errors.run(async () => {
			try {
				const file = await this.#deps.files.getFile(fileId);
				if (!current()) return;
				this.file = file;
				this.#thumbnails.show(file);
				const content = await this.#load(file, abort.signal);
				if (current()) this.content = content;
				else this.#release(content);
			} catch (error) {
				if (!current()) return;
				if (!isNotFound(error)) throw error;
				this.#gone();
			}
		});
		if (current()) this.loading = false;
	}

	/** Stops a running load and releases what the preview holds. */
	close(): void {
		this.#reset();
	}

	/** Draws the current PDF page onto `canvas`; a failure sets `pageFailed`. */
	async renderPage(canvas: HTMLCanvasElement): Promise<void> {
		const content = this.content;
		if (content?.kind !== 'pdf') return;
		const render = ++this.#renders;
		this.pageFailed = false;
		try {
			await content.document.render(this.page, canvas, pdfScale());
		} catch {
			if (render === this.#renders) this.pageFailed = true;
		}
	}

	async download(): Promise<void> {
		const file = this.file;
		if (file) await this.errors.run(() => this.#deps.downloader.download(file.id, file.name));
	}

	previousPage(): void {
		if (this.canPreviousPage) this.page -= 1;
	}

	nextPage(): void {
		if (this.canNextPage) this.page += 1;
	}

	/** Reloads on change-feed batches from `source` until the returned function is called. */
	follow(source: ChangeSource): () => void {
		return source.subscribe((batch) => this.onChanges(batch));
	}

	/**
	 * A resync or a new version of the shown file reloads it; a details change refreshes only the
	 * details. Other kinds are not this view model's to show.
	 */
	onChanges(batch: ChangeBatch): void {
		const fileId = this.file?.id;
		if (!fileId) return;
		const kinds = batch.changes.filter((change) => change.fileId === fileId).map((change) => change.kind);
		if (batch.resync || kinds.some((kind) => CONTENT_CHANGES.has(kind))) void this.open(fileId);
		else if (kinds.some((kind) => DETAIL_CHANGES.has(kind))) void this.#refresh(fileId);
	}

	/** Re-reads the file's details, keeping the content; a file that is gone shows not found. */
	async #refresh(fileId: string): Promise<void> {
		const generation = this.#generation;
		const current = () => generation === this.#generation;
		await this.errors.run(async () => {
			try {
				const file = await this.#deps.files.getFile(fileId);
				if (current()) this.file = file;
			} catch (error) {
				if (!current()) return;
				if (!isNotFound(error)) throw error;
				this.#reset();
				this.#gone();
			}
		});
	}

	#gone(): void {
		this.notFound = true;
		this.file = null;
	}

	#reset(): number {
		this.#abort?.abort();
		this.#abort = null;
		this.#thumbnails.reset();
		this.#release(this.content);
		this.content = null;
		this.notFound = false;
		this.loading = false;
		this.page = 1;
		this.pageFailed = false;
		this.#renders++;
		return ++this.#generation;
	}

	async #load(file: DriveFile, signal: AbortSignal): Promise<PreviewContent> {
		const type = previewType(file);
		if (!type) return { kind: 'none', reason: 'unsupported' };
		const limit = PREVIEW_LIMITS[type.kind];
		if (file.size > limit) return { kind: 'none', reason: 'tooLarge' };
		try {
			return await this.#present(type, await this.#deps.content.read(file.id, { limit, signal }));
		} catch (error) {
			// A newer, larger version than the one `file` describes.
			if (error instanceof ContentTooLargeError) return { kind: 'none', reason: 'tooLarge' };
			throw error;
		}
	}

	async #present(type: PreviewType, blob: Blob): Promise<PreviewContent> {
		switch (type.kind) {
			case 'text':
				return { kind: 'text', text: await blob.text() };
			case 'markdown':
				return { kind: 'markdown', html: this.#render(await blob.text()) };
			case 'pdf':
				return this.#pdf(blob);
			default:
				// Labelled with the allow-listed type, never the stored one, so the URL cannot be
				// opened as a document that runs script.
				return { kind: type.kind, url: this.#deps.objectUrls.create(new Blob([blob], { type: type.mime })) };
		}
	}

	async #pdf(blob: Blob): Promise<PreviewContent> {
		try {
			const document = await this.#deps.loadPdf(new Uint8Array(await blob.arrayBuffer()));
			return { kind: 'pdf', document };
		} catch {
			return { kind: 'none', reason: 'unreadable' };
		}
	}

	#release(content: PreviewContent | null): void {
		if (content === null) return;
		if ('url' in content) this.#deps.objectUrls.revoke(content.url);
		if (content.kind === 'pdf') void content.document.destroy();
	}
}
