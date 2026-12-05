import { describe, expect, it, vi } from 'vitest';
import { createPdfLoader, PDF_OPTIONS, type PdfJs } from './pdf';

class Cancelled extends Error {
	override name = 'RenderingCancelledException';
}

/** A pdf.js stand-in: records getDocument calls and lets a test finish renders by hand. */
function fakePdfJs(numPages = 2) {
	const renders: Array<{ page: number; resolve: () => void; reject: (error: Error) => void; cancelled: boolean }> = [];
	const destroyed = vi.fn(async () => undefined);
	const pdfjs = {
		GlobalWorkerOptions: { workerPort: null as Worker | null },
		getDocument: vi.fn((_params: Parameters<PdfJs['getDocument']>[0]) => ({
			promise: Promise.resolve({
				numPages,
				getPage: async (page: number) => ({
					getViewport: ({ scale }: { scale: number }) => ({ width: 100.7 * scale, height: 200.2 * scale }),
					render: () => {
						const { promise, resolve, reject } = Promise.withResolvers<void>();
						const entry = { page, resolve, reject, cancelled: false };
						renders.push(entry);
						return {
							promise,
							cancel: () => {
								entry.cancelled = true;
								reject(new Cancelled());
							}
						};
					}
				})
			}),
			destroy: destroyed
		}))
	};
	return { pdfjs, renders, destroyed };
}

const BYTES = new TextEncoder().encode('%PDF-1.7');

describe('createPdfLoader', () => {
	it('parses in one shared worker with WebAssembly and XFA off', async () => {
		const { pdfjs } = fakePdfJs();
		const worker = { name: 'pdf.js' } as unknown as Worker;
		const createWorker = vi.fn(() => worker);
		const load = createPdfLoader({ library: async () => pdfjs, createWorker });

		const first = await load(BYTES);
		await load(BYTES);

		expect(createWorker).toHaveBeenCalledOnce();
		expect(pdfjs.GlobalWorkerOptions.workerPort).toBe(worker);
		expect(pdfjs.getDocument).toHaveBeenCalledWith({ ...PDF_OPTIONS, data: BYTES });
		expect(PDF_OPTIONS).toMatchObject({ useWasm: false, enableXfa: false });
		expect(first.pageCount).toBe(2);
	});

	it('sizes the canvas to the page and finishes when pdf.js has drawn it', async () => {
		const { pdfjs, renders } = fakePdfJs();
		const document = await createPdfLoader({ library: async () => pdfjs, createWorker: () => ({}) as Worker })(BYTES);
		const canvas = { width: 0, height: 0 } as HTMLCanvasElement;

		const rendering = document.render(2, canvas, 2);
		await vi.waitFor(() => expect(renders).toHaveLength(1));
		renders[0]!.resolve();
		await rendering;

		expect(renders[0]!.page).toBe(2);
		expect([canvas.width, canvas.height]).toEqual([201, 400]);
	});

	it('cancels a render that a newer one replaces, without failing', async () => {
		const { pdfjs, renders, destroyed } = fakePdfJs();
		const document = await createPdfLoader({ library: async () => pdfjs, createWorker: () => ({}) as Worker })(BYTES);
		const canvas = { width: 0, height: 0 } as HTMLCanvasElement;

		const first = document.render(1, canvas, 1);
		await vi.waitFor(() => expect(renders).toHaveLength(1));
		const second = document.render(2, canvas, 1);
		await vi.waitFor(() => expect(renders).toHaveLength(2));
		renders[1]!.resolve();

		await expect(first).resolves.toBeUndefined();
		await expect(second).resolves.toBeUndefined();
		expect(renders.map((r) => r.cancelled)).toEqual([true, false]);

		await document.destroy();
		expect(destroyed).toHaveBeenCalledOnce();
	});

	it('loads pdf.js again after a failed first load', async () => {
		const { pdfjs } = fakePdfJs();
		const library = vi.fn<() => Promise<PdfJs>>().mockRejectedValueOnce(new Error('offline')).mockResolvedValue(pdfjs);
		const load = createPdfLoader({ library, createWorker: () => ({}) as Worker });

		await expect(load(BYTES)).rejects.toThrow('offline');
		await expect(load(BYTES)).resolves.toMatchObject({ pageCount: 2 });
	});
});
