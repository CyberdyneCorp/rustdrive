/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const CONFIG = { issuer: 'https://id.example', clientId: 'rustdrive-web', apiBaseUrl: 'https://api.example' };

describe('loadServices', () => {
	beforeEach(() => {
		vi.resetModules();
		vi.stubGlobal(
			'fetch',
			vi.fn(async () => new Response(JSON.stringify(CONFIG), { headers: { 'content-type': 'application/json' } }))
		);
	});

	afterEach(() => vi.unstubAllGlobals());

	it('wires the preview services and a client for every phase-3 area', async () => {
		const di = await import('./di');
		const { NotWiredError } = await import('./models/notWired');

		const app = await di.loadServices();

		expect(typeof app.preview.content.read).toBe('function');
		expect(typeof app.preview.loadPdf).toBe('function');
		const calls = [
			() => app.metadata.listDocuments('f'),
			() => app.metadata.listSchemas(),
			() => app.labels.listLabels(),
			() => app.labels.attachLabel('f', 'finance'),
			() => app.search.search({ q: 'name ~ "q4"' }),
			() => app.search.filterFields()
		];
		for (const call of calls) await expect(call()).rejects.toBeInstanceOf(NotWiredError);
		// Mapped to the API: without a session they fail on the token, before any request.
		await expect(app.annotations.listAnnotations('f')).rejects.not.toBeInstanceOf(NotWiredError);
		await expect(app.comments.listThreads('f')).rejects.not.toBeInstanceOf(NotWiredError);
		// Not wired means no request either: the only fetch was the runtime config.
		expect(fetch).toHaveBeenCalledOnce();
	});
});
