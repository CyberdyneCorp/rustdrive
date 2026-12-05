import { describe, expect, it, vi } from 'vitest';
import { ConfigError, loadConfig, parseConfig } from './config';

const VALID = {
	issuer: 'http://127.0.0.1:28000',
	clientId: 'cyb_web',
	apiBaseUrl: 'http://127.0.0.1:8080'
};

describe('parseConfig', () => {
	it('accepts a complete config', () => {
		expect(parseConfig({ ...VALID, extra: true })).toEqual(VALID);
	});

	it('reads the optional protocol URLs, treating an empty one as absent', () => {
		const urls = { s3Url: 'https://s3.drive.example', davUrl: 'https://dav.drive.example/dav/' };
		expect(parseConfig({ ...VALID, ...urls })).toStrictEqual({ ...VALID, ...urls });
		expect(parseConfig({ ...VALID, s3Url: '', davUrl: '' })).toStrictEqual(VALID);
	});

	it.each([
		['not a URL', { s3Url: 's3.example.com' }],
		['not a string', { davUrl: 42 }],
		['not http(s)', { s3Url: 'javascript:alert(1)', davUrl: 'data:text/plain,x' }]
	])('drops an optional protocol URL that is %s instead of failing', (_name, urls) => {
		const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
		expect(parseConfig({ ...VALID, ...urls })).toStrictEqual(VALID);
		expect(warn).toHaveBeenCalled();
		warn.mockRestore();
	});

	it.each([
		['not an object', 'x'],
		['missing client id', { ...VALID, clientId: '' }],
		['missing issuer', { clientId: 'c', apiBaseUrl: VALID.apiBaseUrl }],
		['issuer not a URL', { ...VALID, issuer: 'pyloros' }],
		['api not a URL', { ...VALID, apiBaseUrl: 'api' }]
	])('rejects %s', (_name, raw) => {
		expect(() => parseConfig(raw)).toThrow(ConfigError);
	});
});

describe('loadConfig', () => {
	it('fetches /config.json without the HTTP cache', async () => {
		let seen: { url: string; init?: RequestInit } | null = null;
		const fetchFn = async (url: RequestInfo | URL, init?: RequestInit) => {
			seen = { url: String(url), init };
			return Response.json(VALID);
		};
		await expect(loadConfig(fetchFn)).resolves.toEqual(VALID);
		expect(seen).toEqual({ url: '/config.json', init: { cache: 'no-store' } });
	});

	it('fails on a non-2xx response', async () => {
		const fetchFn = async () => new Response('nope', { status: 404 });
		await expect(loadConfig(fetchFn)).rejects.toThrow(ConfigError);
	});
});
