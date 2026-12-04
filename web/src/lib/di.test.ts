import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const CONFIG = { issuer: 'https://id.example', clientId: 'rustdrive-web', apiBaseUrl: 'https://api.example' };

describe('loadPublicServices', () => {
	beforeEach(() => {
		vi.resetModules();
		vi.stubGlobal(
			'fetch',
			vi.fn(async () => new Response(JSON.stringify(CONFIG), { headers: { 'content-type': 'application/json' } }))
		);
	});

	afterEach(() => vi.unstubAllGlobals());

	it('builds the token-only client and no auth service', async () => {
		const di = await import('./di');

		const loaded = await di.loadPublicServices();

		expect(loaded.config).toEqual(CONFIG);
		expect(di.publicServices()).toBe(loaded);
		expect(() => di.services()).toThrow(/before loadServices/);
	});

	it('loads the signed-in services only when a page asks for them', async () => {
		const di = await import('./di');

		const loaded = await di.loadPublicServices();

		expect(loaded.signedIn).toBe(di.loadServices);
		expect(() => di.services()).toThrow(/before loadServices/);
	});
});
