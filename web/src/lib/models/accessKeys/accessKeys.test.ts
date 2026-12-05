import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { ACCESS_KEY_PAGE_SIZE, httpAccessKeysService } from './AccessKeysService';
import { connectionUrl } from './endpoints';
import { FakeAccessKeysService } from './FakeAccessKeysService';
import { isAccessKeyLabel, isGuestOnly, type AccessKey } from './types';

const KEY: AccessKey = { id: 'RDKAAAAAAAAAAAAAAAAA', kind: 's3', label: 'backup', readOnly: false, createdAt: '2026-12-01T00:00:00Z' };
const OLDER: AccessKey = { ...KEY, id: 'RDKBBBBBBBBBBBBBBBBB', kind: 'webdav' };

interface Sent {
	path: string;
	method: string;
	body?: unknown;
}

/** An ApiFetch that records requests and answers them in order with `bodies` (the last repeats). */
function recordingApi(...bodies: unknown[]) {
	const sent: Sent[] = [];
	const api: ApiFetch = async (path, init) => {
		sent.push({ path, method: init?.method ?? 'GET', body: typeof init?.body === 'string' ? JSON.parse(init.body) : undefined });
		const body = bodies[Math.min(sent.length - 1, bodies.length - 1)] ?? null;
		return new Response(body === null ? null : JSON.stringify(body), {
			status: body === null ? 204 : 200,
			headers: { 'content-type': 'application/json' }
		});
	};
	return { api, sent };
}

describe('httpAccessKeysService', () => {
	it('lists every credential, page by page', async () => {
		const { api, sent } = recordingApi({ keys: [KEY], nextPageToken: 'p2' }, { keys: [OLDER], nextPageToken: null });

		expect(await httpAccessKeysService(api).list()).toEqual([KEY, OLDER]);
		expect(sent.map((s) => s.path)).toEqual([
			`/v1/access-keys?pageSize=${ACCESS_KEY_PAGE_SIZE}`,
			`/v1/access-keys?pageSize=${ACCESS_KEY_PAGE_SIZE}&pageToken=p2`
		]);
	});

	it('creates, revokes and asks who the caller is', async () => {
		const created = { key: KEY, secret: 's'.repeat(40) };
		const me = { subject: 'ada', tenantId: 't', roles: ['member'], scopes: [], permissions: [] };
		const { api, sent } = recordingApi(created, null, me);
		const service = httpAccessKeysService(api);

		expect(await service.create({ kind: 's3', label: 'backup', readOnly: true, rootId: 'f1', expiresAt: null })).toEqual(created);
		await service.revoke('RDK/1');
		expect(await service.caller()).toEqual(me);

		expect(sent).toEqual([
			{ path: '/v1/access-keys', method: 'POST', body: { kind: 's3', label: 'backup', readOnly: true, rootId: 'f1', expiresAt: null } },
			{ path: '/v1/access-keys/RDK%2F1', method: 'DELETE' },
			{ path: '/v1/me', method: 'GET' }
		]);
	});
});

describe('access key rules', () => {
	it('accepts labels of 1 to 100 characters without control characters', () => {
		expect(isAccessKeyLabel('laptop rclone')).toBe(true);
		expect(isAccessKeyLabel('é'.repeat(100))).toBe(true);
		expect(isAccessKeyLabel('')).toBe(false);
		expect(isAccessKeyLabel('x'.repeat(101))).toBe(false);
		expect(isAccessKeyLabel('tab\there')).toBe(false);
	});

	it('treats a caller with no role but guest as guest-only', () => {
		expect(isGuestOnly({ roles: ['guest'] })).toBe(true);
		expect(isGuestOnly({ roles: [] })).toBe(true);
		expect(isGuestOnly({ roles: ['guest', 'member'] })).toBe(false);
		expect(isGuestOnly({ roles: ['admin'] })).toBe(false);
	});

	it('picks the S3 endpoint or the WebDAV mount URL', () => {
		const endpoints = { s3Url: 'https://s3.example', davUrl: 'https://dav.example/dav/' };
		expect(connectionUrl('s3', endpoints)).toBe('https://s3.example');
		expect(connectionUrl('webdav', endpoints)).toBe('https://dav.example/dav/');
		expect(connectionUrl('webdav', {})).toBeNull();
	});
});

describe('FakeAccessKeysService', () => {
	it('returns the secret once and lists newest first without it', async () => {
		const service = new FakeAccessKeysService();
		const first = await service.create({ kind: 's3', label: 'one' });
		const second = await service.create({ kind: 'webdav', label: 'two' });

		expect(first.secret).toHaveLength(40);
		expect(second.secret).toHaveLength(32);
		const listed = await service.list();
		expect(listed.map((k) => k.label)).toEqual(['two', 'one']);
		expect(JSON.stringify(listed)).not.toContain(first.secret);
	});

	it('applies the server rules: guest 403, bad label 400, unreadable root 404, file root 400, unknown revoke 404', async () => {
		const service = new FakeAccessKeysService();
		service.readable.set('folder', 'folder');
		service.readable.set('file', 'file');

		await expect(service.create({ kind: 's3', label: '' })).rejects.toMatchObject({ status: 400 });
		await expect(service.create({ kind: 's3', label: 'x', rootId: 'hidden' })).rejects.toMatchObject({ status: 404 });
		await expect(service.create({ kind: 's3', label: 'x', rootId: 'file' })).rejects.toMatchObject({ status: 400 });
		await expect(service.create({ kind: 's3', label: 'x', rootId: 'folder' })).resolves.toBeDefined();
		await expect(service.revoke('RDKUNKNOWN')).rejects.toMatchObject({ status: 404 });
		service.me = { ...service.me, roles: ['guest'] };
		await expect(service.create({ kind: 's3', label: 'x' })).rejects.toMatchObject({ status: 403 });
	});
});
