import { describe, expect, it } from 'vitest';
import { ApiError } from '../problem';
import { FakeSitesApi } from './FakeSitesApi';
import { acceptsCustomDomain, isSiteSlug, type PublishSiteRequest } from './types';

async function code(promise: Promise<unknown>): Promise<string | undefined> {
	try {
		await promise;
		return undefined;
	} catch (error) {
		return error instanceof ApiError ? error.problem.code : String(error);
	}
}

const BLOG: PublishSiteRequest = { target: 'rustdrive', slug: 'blog' };

describe('site slugs', () => {
	it('follow the server rules', () => {
		for (const ok of ['abc', 'my-site', 'a'.repeat(63)]) expect(isSiteSlug(ok), ok).toBe(true);
		for (const bad of ['ab', 'a'.repeat(64), '-abc', 'abc-', 'Abc', 'a_b', 'www', 'xn--80ak6aa92e']) {
			expect(isSiteSlug(bad), bad).toBe(false);
		}
		expect(acceptsCustomDomain('ipfs')).toBe(true);
		expect(acceptsCustomDomain('rustdrive')).toBe(false);
	});
});

describe('FakeSitesApi', () => {
	it('needs the permission and manage access, and answers 404 for unreadable folders', async () => {
		const api = new FakeSitesApi();
		api.addFolder('mine');
		api.addFolder('shared', 'write');
		expect(await code(api.preview('nobody', BLOG))).toBe('not_found');
		expect(await code(api.preview('shared', BLOG))).toBe('forbidden');
		api.canPublish = false;
		expect(await code(api.preview('mine', BLOG))).toBe('forbidden');
	});

	it('publishes only with the token of the same preview, once', async () => {
		const api = new FakeSitesApi();
		api.addFolder('f', 'manage', 3, 300, 1);
		const preview = await api.preview('f', BLOG);
		expect(preview).toMatchObject({ fileCount: 3, skipped: 1, permanent: false });
		const other = { ...BLOG, slug: 'docs' };
		expect(await code(api.publish('f', other, preview.confirmationToken))).toBe('confirmation_invalid');
		expect((await api.publish('f', BLOG, preview.confirmationToken)).state).toBe('published');
		expect(await code(api.publish('f', BLOG, preview.confirmationToken))).toBe('confirmation_invalid');
	});

	it('refuses a token once the folder changed since the preview', async () => {
		const api = new FakeSitesApi();
		api.addFolder('f', 'manage', 10);
		const preview = await api.preview('f', BLOG);
		api.addFolder('f', 'manage', 11);
		expect(await code(api.publish('f', BLOG, preview.confirmationToken))).toBe('confirmation_invalid');
	});

	it('keeps slugs unique among live sites and custom domains for IPFS', async () => {
		const api = new FakeSitesApi();
		api.addFolder('a');
		api.addFolder('b');
		const first = await api.preview('a', BLOG);
		await api.publish('a', BLOG, first.confirmationToken);
		expect(await code(api.preview('b', BLOG))).toBe('slug_taken');
		const domain = { ...BLOG, slug: 'docs', customDomain: 'docs.example.com' };
		expect(await code(api.preview('b', domain))).toBe('invalid_request');
		const unpublished = await api.unpublish('a');
		expect(unpublished.site.state).toBe('unpublished');
		expect((await api.preview('b', BLOG)).slug).toBe('blog');
	});

	it('says that an Arweave site stays on the network', async () => {
		const api = new FakeSitesApi();
		api.addFolder('f');
		const request: PublishSiteRequest = { target: 'arweave', slug: 'forever' };
		const preview = await api.preview('f', request);
		expect(preview.permanent).toBe(true);
		await api.publish('f', request, preview.confirmationToken);
		expect((await api.unpublish('f')).notice).toMatch(/permanently/);
		expect((await api.list()).sites).toHaveLength(1);
	});

	it('republishes a live site under its own slug, keeping the site', async () => {
		const api = new FakeSitesApi();
		api.addFolder('f');
		const first = await api.preview('f', BLOG);
		const site = await api.publish('f', BLOG, first.confirmationToken);
		api.now = () => '2026-12-07T10:00:00Z';
		const again = await api.preview('f', { ...BLOG, spaFallback: true });
		const republished = await api.publish('f', { ...BLOG, spaFallback: true }, again.confirmationToken);
		expect(republished).toMatchObject({ id: site.id, spaFallback: true, publishedAt: '2026-12-07T10:00:00Z' });
		expect((await api.list()).sites).toHaveLength(1);
	});
});
