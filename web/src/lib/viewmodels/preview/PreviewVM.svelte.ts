import type { ChangeBatch, ChangeSource } from '$lib/models/changes/ChangeFeed';
import type { DriveApi } from '$lib/models/drive/DriveApi';
import type { Downloader } from '$lib/models/drive/download';
import type { DriveFile } from '$lib/models/drive/types';
import type { FileContent, ObjectUrls } from '$lib/models/preview/content';
import { renderMarkdown, type SafeMarkdownHtml } from '$lib/models/preview/markdown';
import type { PdfDocument, PdfLoader } from '$lib/models/preview/pdf';
import { PREVIEW_LIMITS, previewType, type PreviewType } from '$lib/models/preview/previewType';
import { ApiError } from '$lib/models/problem';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';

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

export interface PreviewDeps {
	files: Pick<DriveApi, 'getFile'>;
	content: FileContent;
	downloader: Downloader;
	objectUrls: ObjectUrls;
	loadPdf: PdfLoader;
	renderMarkdown?: (source: string) => SafeMarkdownHtml;
	timers?: Timers;
}

/**
 * One file's preview. The content comes from the download endpoint; its type decides the view
 * (`previewType`): images, audio and video as object URLs of a re-typed Blob, text as text,
 * Markdown as HTML without raw HTML, PDF through pdf.js. HTML, SVG and unknown types are never
 * previewed. `close` (or opening another file) releases the object URL and the PDF.
 */
export class PreviewVM {
	file = $state<DriveFile | null>(null);
	/** Null while loading, and after a failure or close. */
	content = $state<PreviewContent | null>(null);
	notFound = $state(false);
	/** The PDF page shown, 1-based. */
	page = $state(1);
	readonly errors: ErrorPresenterVM;
	readonly #deps: PreviewDeps;
	readonly #render: (source: string) => SafeMarkdownHtml;
	/** Counts opens and closes, so a superseded load drops its result. */
	#generation = 0;
	#abort: AbortController | null = null;

	constructor(deps: PreviewDeps) {
		this.#deps = deps;
		this.#render = deps.renderMarkdown ?? renderMarkdown;
		this.errors = new ErrorPresenterVM(deps.timers);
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
		await this.errors.run(async () => {
			try {
				const file = await this.#deps.files.getFile(fileId);
				if (!current()) return;
				this.file = file;
				const content = await this.#load(file, abort.signal);
				if (current()) this.content = content;
				else this.#release(content);
			} catch (error) {
				if (!current()) return;
				if (!(error instanceof ApiError && error.status === 404)) throw error;
				this.notFound = true;
				this.file = null;
			}
		});
	}

	/** Stops a running load and releases what the preview holds. */
	close(): void {
		this.#reset();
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

	/** A new version, a rename or a deletion of the shown file reloads it. */
	onChanges(batch: ChangeBatch): void {
		const fileId = this.file?.id;
		if (fileId && (batch.resync || batch.changes.some((change) => change.fileId === fileId))) {
			void this.open(fileId);
		}
	}

	#reset(): number {
		this.#abort?.abort();
		this.#abort = null;
		this.#release(this.content);
		this.content = null;
		this.notFound = false;
		this.page = 1;
		return ++this.#generation;
	}

	async #load(file: DriveFile, signal: AbortSignal): Promise<PreviewContent> {
		const type = previewType(file);
		if (!type) return { kind: 'none', reason: 'unsupported' };
		if (file.size > PREVIEW_LIMITS[type.kind]) return { kind: 'none', reason: 'tooLarge' };
		const blob = await this.#deps.content.read(file.id, signal);
		return this.#present(type, blob);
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
