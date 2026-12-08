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

	it('wires the preview services and a client for every phase-3 area, access keys, webhooks and hooks', async () => {
		const di = await import('./di');
		const { SessionExpiredError } = await import('./models/auth/AuthService');

		const app = await di.loadServices();

		expect(typeof app.preview.content.read).toBe('function');
		expect(typeof app.preview.loadPdf).toBe('function');
		const calls = [
			() => app.labels.listLabels(),
			() => app.labels.attachLabel('f', 'finance'),
			() => app.search.search({ q: 'name ~ "q4"' }),
			() => app.search.filterFields(),
			() => app.metadata.listDocuments('f'),
			() => app.metadata.listSchemas(),
			() => app.annotations.listAnnotations('f'),
			() => app.comments.listThreads('f'),
			() => app.accessKeys.list(),
			() => app.accessKeys.caller(),
			() => app.webhooks.list(),
			() => app.hooks.bindings(),
			() => app.sites.list()
		];
		// Every phase-3 area is mapped to the API: without a session each call fails on the
		// token, before any request.
		for (const call of calls) await expect(call()).rejects.toBeInstanceOf(SessionExpiredError);
		// The phase-6 clients are contract stubs until their wave-2 streams: 501, no request.
		const stubs = [() => app.storage.storage('f'), () => app.credits.get()];
		for (const call of stubs) {
			await expect(call()).rejects.toMatchObject({ problem: { status: 501, code: 'not_implemented' } });
		}
		// The only fetch was the runtime config.
		expect(fetch).toHaveBeenCalledOnce();
	});
});
