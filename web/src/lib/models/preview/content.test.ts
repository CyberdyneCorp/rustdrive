import { describe, expect, it } from 'vitest';
import { ContentTooLargeError, httpFileContent } from './content';

/**
 * An ApiFetch answering every request with `chunks` and `headers`, recording the paths. With
 * `endless`, the body never ends after its chunks, so only the reader's cap can stop the read.
 */
function fakeApi(chunks: Uint8Array[], { headers = {}, endless = false }: { headers?: Record<string, string>; endless?: boolean } = {}) {
	const paths: string[] = [];
	let cancelled = false;
	const api = async (path: string) => {
		paths.push(path);
		const body = new ReadableStream<Uint8Array>({
			start(controller) {
				for (const chunk of chunks) controller.enqueue(chunk);
				if (!endless) controller.close();
			},
			cancel: () => void (cancelled = true)
		});
		return new Response(body, { headers });
	};
	return { api, paths, cancelled: () => cancelled };
}

const bytes = (n: number) => new Uint8Array(n).fill(65);

describe('httpFileContent', () => {
	it('reads the content from the download endpoint with its media type', async () => {
		const { api, paths } = fakeApi([bytes(3), bytes(2)], { headers: { 'Content-Type': 'text/plain' } });

		const blob = await httpFileContent(api).read('f/1', { limit: 5 });

		expect(paths).toEqual(['/v1/files/f%2F1/content']);
		expect(await blob.text()).toBe('AAAAA');
		expect(blob.type).toBe('text/plain');
	});

	it('rejects a declared length over the limit without reading the body', async () => {
		const { api, cancelled } = fakeApi([bytes(6)], { headers: { 'Content-Length': '6' }, endless: true });

		await expect(httpFileContent(api).read('f', { limit: 5 })).rejects.toBeInstanceOf(ContentTooLargeError);
		expect(cancelled()).toBe(true);
	});

	it('stops reading once the received bytes pass the limit', async () => {
		const { api, cancelled } = fakeApi([bytes(4), bytes(4)], { endless: true });

		await expect(httpFileContent(api).read('f', { limit: 5 })).rejects.toMatchObject({ limit: 5 });
		expect(cancelled()).toBe(true);
	});
});
