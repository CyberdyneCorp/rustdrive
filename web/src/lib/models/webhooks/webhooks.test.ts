import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { FakeWebhooksApi } from './FakeWebhooksApi';
import { httpWebhooksApi } from './httpWebhooksApi';
import { isTargetUrl } from './types';

const unused: ApiFetch = async () => {
	throw new Error('the stub must not call the API');
};

describe('webhook rules', () => {
	it('accepts only credential-free https targets of at most 2048 characters', () => {
		expect(isTargetUrl('https://hooks.example.com/rd')).toBe(true);
		expect(isTargetUrl('http://hooks.example.com/rd')).toBe(false);
		expect(isTargetUrl('https://user:pw@hooks.example.com/')).toBe(false);
		expect(isTargetUrl('not a url')).toBe(false);
		expect(isTargetUrl(`https://a.example/${'x'.repeat(2048)}`)).toBe(false);
	});
});

describe('httpWebhooksApi (contract stub)', () => {
	it('rejects every call with 501 without calling the API', async () => {
		const api = httpWebhooksApi(unused);
		await expect(api.list()).rejects.toMatchObject({ status: 501, problem: { code: 'not_implemented' } });
		await expect(api.replay('w', 'c')).rejects.toMatchObject({ status: 501 });
	});
});

describe('FakeWebhooksApi', () => {
	it('returns the secret once and never lists it', async () => {
		const api = new FakeWebhooksApi();
		const created = await api.create({ targetUrl: 'https://hooks.example.com/rd', filter: {} });

		expect(created.secret).toMatch(/^whsec_/);
		const listed = await api.list();
		expect(listed).toHaveLength(1);
		expect(JSON.stringify(listed)).not.toContain(created.secret);
		expect(JSON.stringify(await api.get(created.id))).not.toContain(created.secret);
	});

	it('applies the server rules: 403 without the permission, 422 egress, 404 unreadable filter', async () => {
		const api = new FakeWebhooksApi();
		api.readable.add('folder-1');

		await expect(api.create({ targetUrl: 'http://10.0.0.5/hook', filter: {} })).rejects.toMatchObject({
			status: 422,
			problem: { code: 'egress_blocked' }
		});
		await expect(api.create({ targetUrl: 'https://169.254.169.254/', filter: {} })).rejects.toMatchObject({ status: 422 });
		await expect(api.create({ targetUrl: 'https://h.example/', filter: { folderIds: ['hidden'] } })).rejects.toMatchObject({ status: 404 });
		await expect(api.create({ targetUrl: 'https://h.example/', filter: { folderIds: ['folder-1'] } })).resolves.toBeDefined();
		api.canManage = false;
		await expect(api.create({ targetUrl: 'https://h.example/', filter: {} })).rejects.toMatchObject({ status: 403 });
	});

	it('disables, re-enables, replays and deletes', async () => {
		const api = new FakeWebhooksApi();
		const { id } = await api.create({ targetUrl: 'https://h.example/', filter: {} });

		expect(await api.update(id, { active: false })).toMatchObject({ status: 'disabled', disabledReason: 'owner' });
		expect(await api.update(id, { active: true })).toMatchObject({ status: 'active', disabledReason: null });
		await api.replay(id, 'cursor-1');
		expect(api.replays).toEqual([[id, 'cursor-1']]);
		await expect(api.replay(id, 'expired')).rejects.toMatchObject({ status: 410 });
		await api.remove(id);
		await expect(api.get(id)).rejects.toMatchObject({ status: 404 });
		await expect(api.deliveries(id)).rejects.toMatchObject({ status: 404 });
	});

	it('pages the delivery log', async () => {
		const api = new FakeWebhooksApi();
		const { id } = await api.create({ targetUrl: 'https://h.example/', filter: {} });
		const entry = { webhookId: 'msg_1', kind: 'file.created', attempt: 1, status: 'failed' as const, at: api.now() };
		api.logs.set(id, Array.from({ length: 60 }, (_, i) => ({ ...entry, attempt: i + 1 })));

		const first = await api.deliveries(id);
		expect(first.deliveries).toHaveLength(50);
		const second = await api.deliveries(id, first.nextPageToken);
		expect(second.deliveries).toHaveLength(10);
		expect(second.nextPageToken).toBeUndefined();
	});
});
