import workerUrl from 'pdfjs-dist/build/pdf.worker.min.mjs?url';

/** An open PDF: its page count, and drawing one page onto a canvas. */
export interface PdfDocument {
	readonly pageCount: number;
	/** Draws page `pageNumber` (1-based) at `scale`; a newer render on the same document cancels this one. */
	render(pageNumber: number, canvas: HTMLCanvasElement, scale: number): Promise<void>;
	destroy(): Promise<void>;
}

/** Parses PDF bytes; rejects when they are not a PDF. */
export type PdfLoader = (data: Uint8Array) => Promise<PdfDocument>;

/** The part of pdf.js this module uses, so tests can hand in a fake. */
export interface PdfJs {
	GlobalWorkerOptions: { workerPort: Worker | null };
	getDocument(params: typeof PDF_OPTIONS & { data: Uint8Array }): {
		promise: Promise<PdfJsDocument>;
		destroy(): Promise<void>;
	};
}

interface PdfJsDocument {
	numPages: number;
	getPage(pageNumber: number): Promise<PdfJsPage>;
}

interface PdfJsViewport {
	width: number;
	height: number;
}

interface PdfJsPage {
	getViewport(params: { scale: number }): PdfJsViewport;
	render(params: { canvas: HTMLCanvasElement; viewport: PdfJsViewport }): { promise: Promise<void>; cancel(): void };
}

/**
 * Parsing runs in pdf.js's module worker (a same-origin script: CSP `worker-src 'self'`). The
 * worker gets no WebAssembly (`script-src` has no `'wasm-unsafe-eval'`), so JPEG 2000 and JBIG2
 * images are skipped, and no XFA forms. Pages are drawn on the main thread onto one canvas;
 * nothing from the file becomes DOM.
 */
export const PDF_OPTIONS = {
	useWasm: false,
	enableXfa: false,
	disableWorkerRendering: true,
	stopAtErrors: false
} as const;

export interface PdfLoaderOptions {
	/** Loads pdf.js; the default imports it on first use, so the app bundle does not carry it. */
	library?: () => Promise<PdfJs>;
	/** Starts the parsing worker; called once per loader. */
	createWorker?: () => Worker;
}

const defaultLibrary = async (): Promise<PdfJs> => (await import('pdfjs-dist')) as unknown as PdfJs;
const defaultWorker = () => new Worker(workerUrl, { type: 'module', name: 'pdf.js' });

/** A PdfLoader whose documents all share one pdf.js worker. */
export function createPdfLoader({ library = defaultLibrary, createWorker = defaultWorker }: PdfLoaderOptions = {}): PdfLoader {
	let ready: Promise<PdfJs> | null = null;
	const start = async () => {
		const pdfjs = await library();
		pdfjs.GlobalWorkerOptions.workerPort ??= createWorker();
		return pdfjs;
	};

	return async (data) => {
		ready ??= start().catch((error: unknown) => {
			ready = null;
			throw error;
		});
		const pdfjs = await ready;
		const task = pdfjs.getDocument({ ...PDF_OPTIONS, data });
		const document = await task.promise;
		return new LoadedPdf(document, () => task.destroy());
	};
}

class LoadedPdf implements PdfDocument {
	readonly pageCount: number;
	readonly #document: PdfJsDocument;
	readonly #destroy: () => Promise<void>;
	#rendering: { cancel(): void } | null = null;
	#calls = 0;

	constructor(document: PdfJsDocument, destroy: () => Promise<void>) {
		this.#document = document;
		this.pageCount = document.numPages;
		this.#destroy = destroy;
	}

	async render(pageNumber: number, canvas: HTMLCanvasElement, scale: number): Promise<void> {
		const call = ++this.#calls;
		this.#rendering?.cancel();
		const page = await this.#document.getPage(pageNumber);
		// A newer render started while this one waited for its page: leave the canvas to it.
		if (call !== this.#calls) return;
		const viewport = page.getViewport({ scale });
		canvas.width = Math.floor(viewport.width);
		canvas.height = Math.floor(viewport.height);
		const task = page.render({ canvas, viewport });
		this.#rendering = task;
		try {
			await task.promise;
		} catch (error) {
			// A newer render cancelled this one; that is not a failure.
			if (!isCancelled(error)) throw error;
		} finally {
			if (this.#rendering === task) this.#rendering = null;
		}
	}

	destroy(): Promise<void> {
		this.#calls++;
		this.#rendering?.cancel();
		return this.#destroy();
	}
}

function isCancelled(error: unknown): boolean {
	return error instanceof Error && error.name === 'RenderingCancelledException';
}
