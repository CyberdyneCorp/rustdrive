import { describe, expect, it, vi } from 'vitest';
import { FakeSitesApi } from '$lib/models/sites/FakeSitesApi';
import { PUBLISH_SITE, type PublishSiteRequest } from '$lib/models/sites/types';
import { SitesListVM } from './SitesListVM.svelte';

async function publish(api: FakeSitesApi, folderId: string, request: PublishSiteRequest) {
	api.addFolder(folderId);
	const preview = await api.preview(folderId, request);
	return api.publish(folderId, request, preview.confirmationToken);
}

async function setup(permissions: string[] = [PUBLISH_SITE]) {
	const api = new FakeSitesApi();
	await publish(api, 'a', { target: 'rustdrive', slug: 'blog' });
	await publish(api, 'b', { target: 'arweave', slug: 'forever' });
	const vm = new SitesListVM({ api, permissions: async () => permissions });
	await vm.open();
	return { api, vm };
}

describe('SitesListVM', () => {
	it('lists the live sites, newest first', async () => {
		const { api, vm } = await setup();
		await publish(api, 'c', { target: 'rustdrive', slug: 'gone' });
		await api.unpublish('c');
		await vm.open();

		expect(vm.loaded).toBe(true);
		expect(vm.sites.map((s) => s.slug)).toEqual(['forever', 'blog']);
		expect(vm.canPublish).toBe(true);
	});

	it('pages through the list', async () => {
		const api = new FakeSitesApi();
		for (let i = 0; i < 101; i += 1) await publish(api, `f${i}`, { target: 'rustdrive', slug: `site-${i}` });
		const vm = new SitesListVM({ api, permissions: async () => [] });
		await vm.open();
		expect(vm.sites).toHaveLength(100);

		await vm.loadMore();
		expect(vm.sites).toHaveLength(101);
		expect(vm.nextPageToken).toBeUndefined();
	});

	it('offers no action without drive.site.publish, nor when the permissions fail', async () => {
		const { vm } = await setup([]);
		vm.askUnpublish(vm.sites[0]!);
		vm.republish(vm.sites[0]!);
		expect(vm.canPublish).toBe(false);
		expect(vm.confirming).toBeNull();
		expect(vm.publishing).toBeNull();

		const failing = new SitesListVM({ api: new FakeSitesApi(), permissions: () => Promise.reject(new TypeError('offline')) });
		await failing.open();
		expect(failing.canPublish).toBe(false);
		expect(failing.loaded).toBe(true);
	});

	it('unpublishes after a confirmation and removes the site from the list', async () => {
		const { api, vm } = await setup();
		const unpublish = vi.spyOn(api, 'unpublish');
		const blog = vm.sites.find((s) => s.slug === 'blog')!;
		vm.askUnpublish(blog);
		vm.cancelUnpublish();
		expect(unpublish).not.toHaveBeenCalled();

		vm.askUnpublish(blog);
		await vm.confirmUnpublish();
		expect(vm.sites.map((s) => s.slug)).toEqual(['forever']);
		expect(vm.notice).toEqual({ slug: 'blog', text: 'Unpublished sites stop serving within 60 seconds.' });
		expect(vm.confirming).toBeNull();
	});

	it('says that an unpublished Arweave site stays on the network', async () => {
		const { vm } = await setup();
		vm.askUnpublish(vm.sites.find((s) => s.target === 'arweave')!);
		await vm.confirmUnpublish();

		expect(vm.notice?.text).toMatch(/permanently available on Arweave/);
	});

	it('republishes through the publish dialog and updates the row', async () => {
		const { api, vm } = await setup();
		api.now = () => '2026-12-07T09:00:00Z';
		vm.republish(vm.sites.find((s) => s.slug === 'blog')!);
		const dialog = vm.publishing!;
		expect(dialog.targetLocked).toBe(true);
		expect(dialog.slug).toBe('blog');

		await dialog.loadPreview();
		await dialog.confirm();
		expect(vm.sites[0]).toMatchObject({ slug: 'blog', publishedAt: '2026-12-07T09:00:00Z' });
		expect(vm.sites).toHaveLength(2);
		vm.closePublish();
		expect(vm.publishing).toBeNull();
	});

	it('skips a page that holds only unpublished sites', async () => {
		const api = new FakeSitesApi();
		await publish(api, 'keep', { target: 'rustdrive', slug: 'keep' });
		for (let i = 0; i < 100; i += 1) {
			await publish(api, `f${i}`, { target: 'rustdrive', slug: `old-${i}` });
			await api.unpublish(`f${i}`);
		}
		const vm = new SitesListVM({ api, permissions: async () => [] });
		await vm.open();

		expect(vm.sites.map((s) => s.slug)).toEqual(['keep']);
		expect(vm.nextPageToken).toBeUndefined();
	});
});
