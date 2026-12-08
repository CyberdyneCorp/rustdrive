import { describe, expect, it, vi } from 'vitest';
import { ApiError } from '$lib/models/problem';
import { FakeSitesApi } from '$lib/models/sites/FakeSitesApi';
import type { Site } from '$lib/models/sites/types';
import { PublishDialogVM, SLUG_HINT } from './PublishDialogVM.svelte';

function setup(files = 3, skipped = 0) {
	const api = new FakeSitesApi();
	api.addFolder('f', 'manage', files, 300, skipped);
	const previews = vi.spyOn(api, 'preview');
	const onPublished = vi.fn();
	const vm = new PublishDialogVM({ api, folderId: 'f', onPublished });
	return { api, vm, previews, onPublished };
}

async function publishedSite(api: FakeSitesApi, target: Site['target'] = 'rustdrive'): Promise<Site> {
	const request = { target, slug: 'blog', spaFallback: true };
	const preview = await api.preview('f', request);
	return api.publish('f', request, preview.confirmationToken);
}

describe('PublishDialogVM', () => {
	it('starts empty for a folder without a site', async () => {
		const { vm } = setup();
		await vm.open();

		expect(vm.existing).toBeNull();
		expect(vm.targetLocked).toBe(false);
		expect(vm.errors.error).toBeNull();
	});

	it('republishes a live site: its options are the start and its target is kept', async () => {
		const { api, vm } = setup();
		await publishedSite(api, 'ipfs');
		await vm.open();

		expect(vm.targetLocked).toBe(true);
		expect(vm.request()).toEqual({ target: 'ipfs', slug: 'blog', spaFallback: true });
		vm.setTarget('arweave');
		expect(vm.target).toBe('ipfs');
	});

	it('checks the slug before asking the server', async () => {
		const { vm, previews } = setup();
		vm.slug = 'No Spaces';
		await vm.loadPreview();

		expect(vm.formError).toBe(SLUG_HINT);
		expect(previews).not.toHaveBeenCalled();
	});

	it('shows the server preview and publishes nothing until confirmed', async () => {
		const { api, vm } = setup(12, 2);
		vm.slug = 'blog';
		await vm.loadPreview();

		expect(vm.preview).toMatchObject({ fileCount: 12, skipped: 2, url: 'https://blog.sites.localhost' });
		expect(vm.preview?.notice).toMatch(/public/);
		expect(api.publishCalls).toEqual([]);
		expect(vm.canConfirm).toBe(true);
	});

	it('hides the preview once a field changes, so a confirmation matches the screen', async () => {
		const { vm } = setup();
		vm.slug = 'blog';
		await vm.loadPreview();
		vm.spaFallback = true;

		expect(vm.preview).toBeNull();
		expect(vm.canConfirm).toBe(false);
		vm.spaFallback = false;
		expect(vm.preview).not.toBeNull();
	});

	it('offers a custom domain for IPFS only and drops it when the target changes', async () => {
		const { vm } = setup();
		vm.slug = 'docs';
		vm.setTarget('ipfs');
		expect(vm.offersCustomDomain).toBe(true);
		vm.customDomain = ' docs.example.com ';
		expect(vm.request().customDomain).toBe('docs.example.com');

		vm.setTarget('rustdrive');
		expect(vm.offersCustomDomain).toBe(false);
		expect(vm.customDomain).toBe('');
		expect(vm.request()).not.toHaveProperty('customDomain');
	});

	it('keeps an Arweave confirmation disabled until the slug is typed', async () => {
		const { api, vm } = setup();
		vm.setTarget('arweave');
		vm.slug = 'forever';
		await vm.loadPreview();

		expect(vm.needsTypedSlug).toBe(true);
		expect(vm.canConfirm).toBe(false);
		vm.typedSlug = 'forev';
		expect(vm.canConfirm).toBe(false);
		await vm.confirm();
		expect(api.publishCalls).toEqual([]);

		vm.typedSlug = 'forever';
		expect(vm.canConfirm).toBe(true);
		await vm.confirm();
		expect(vm.published?.state).toBe('building');
	});

	it('publishes with the preview token, once', async () => {
		const { api, vm, onPublished } = setup();
		vm.slug = 'blog';
		await vm.loadPreview();
		await vm.confirm();

		expect(vm.published).toMatchObject({ slug: 'blog', state: 'published' });
		expect(onPublished).toHaveBeenCalledWith(vm.published);
		expect(vm.canConfirm).toBe(false);
		await vm.confirm();
		expect(api.publishCalls).toEqual(['f']);
	});

	it('drops a preview the server no longer accepts and shows why', async () => {
		const { api, vm } = setup(10);
		vm.slug = 'blog';
		await vm.loadPreview();
		api.addFolder('f', 'manage', 11);
		await vm.confirm();

		expect(vm.errors.error?.code).toBe('confirmation_invalid');
		expect(vm.published).toBeNull();
		expect(vm.preview).toBeNull();
	});

	it('shows a refused preview (slug taken)', async () => {
		const { api, vm } = setup();
		api.addFolder('other');
		const preview = await api.preview('other', { target: 'rustdrive', slug: 'blog' });
		await api.publish('other', { target: 'rustdrive', slug: 'blog' }, preview.confirmationToken);
		vm.slug = 'blog';
		await vm.loadPreview();

		expect(vm.errors.error?.code).toBe('slug_taken');
		expect(vm.preview).toBeNull();
	});

	it('keeps listings and the ArNS name on a republish: the server builds the site from the request', async () => {
		const { api, vm } = setup();
		const first = await api.preview('f', { target: 'rustdrive', slug: 'blog', listings: true });
		await api.publish('f', { target: 'rustdrive', slug: 'blog', listings: true }, first.confirmationToken);
		await vm.open();
		expect(vm.request()).toEqual({ target: 'rustdrive', slug: 'blog', spaFallback: false, listings: true });
		await vm.loadPreview();
		await vm.confirm();
		expect(vm.published?.listings).toBe(true);

		api.addFolder('g');
		const arweave = { target: 'arweave' as const, slug: 'forever', arnsName: 'forever-docs' };
		const second = await api.preview('g', arweave);
		await api.publish('g', arweave, second.confirmationToken);
		const again = new PublishDialogVM({ api, folderId: 'g' });
		await again.open();
		expect(again.request()).toEqual({ target: 'arweave', slug: 'forever', spaFallback: false, arnsName: 'forever-docs' });
		await again.loadPreview();
		again.typedSlug = 'forever';
		await again.confirm();
		expect(again.published?.arnsName).toBe('forever-docs');
	});

	it('offers no retry after a failed confirmation: the token is spent', async () => {
		const { api, vm } = setup();
		vi.spyOn(api, 'publish').mockRejectedValueOnce(new TypeError('offline'));
		vm.slug = 'blog';
		await vm.loadPreview();
		await vm.confirm();

		expect(vm.errors.error).not.toBeNull();
		expect(vm.errors.canRetry).toBe(false);
		await vm.errors.retry();
		expect(api.publish).toHaveBeenCalledTimes(1);
	});

	it('is loading while it looks up the live site', async () => {
		const { api, vm } = setup();
		let release!: () => void;
		const gate = new Promise<void>((resolve) => (release = resolve));
		vi.spyOn(api, 'get').mockImplementationOnce(async () => {
			await gate;
			throw new ApiError({ status: 404, title: 'Not found' });
		});
		const opening = vm.open();
		expect(vm.loading).toBe(true);
		release();
		await opening;
		expect(vm.loading).toBe(false);
	});
});
