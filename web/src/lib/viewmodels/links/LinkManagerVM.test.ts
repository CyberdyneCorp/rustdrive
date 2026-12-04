import { describe, expect, it } from 'vitest';
import { ApiError } from '$lib/models/problem';
import { FakeLinksApi } from '$lib/models/sharing/FakeLinksApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { EMPTY_LINK_DRAFT, LinkManagerVM, linkDraftProblem } from './LinkManagerVM.svelte';

const NOW = Date.parse('2026-12-04T10:00:00Z');

function setup() {
	const links = new FakeLinksApi();
	const copied: string[] = [];
	const vm = new LinkManagerVM({
		links,
		clipboard: { writeText: async (text) => void copied.push(text) },
		origin: 'https://drive.example',
		now: () => NOW,
		timers: new FakeTimers()
	});
	return { links, copied, vm };
}

describe('LinkManagerVM', () => {
	it('creates a 7-day view link and shows its full URL with a copy action', async () => {
		const { vm, links, copied } = setup();
		await vm.open('f1');

		expect(await vm.create({ ...EMPTY_LINK_DRAFT, expiresInDays: 7, password: 'pw', maxDownloads: 3 })).toBe(true);

		expect(vm.createdUrl).toBe('https://drive.example/s/token-1');
		expect(links.links[0]).toMatchObject({ role: 'view', expiresAt: '2026-12-11T10:00:00.000Z', hasPassword: true, maxDownloads: 3 });
		expect(vm.links.map((l) => l.id)).toEqual(['link-1']);

		await vm.copy();
		expect(copied).toEqual(['https://drive.example/s/token-1']);
		expect(vm.copied).toBe(true);
	});

	it('keeps an absolute URL from the server as it is', async () => {
		const { vm, links } = setup();
		links.urlPrefix = 'https://share.example/s/';
		await vm.open('f1');
		await vm.create(EMPTY_LINK_DRAFT);
		expect(vm.createdUrl).toBe('https://share.example/s/token-1');
	});

	it('shows the URL once: forgotten when the dialog closes, never in the list', async () => {
		const { vm } = setup();
		await vm.open('f1');
		await vm.create(EMPTY_LINK_DRAFT);

		vm.forgetCreated();
		await vm.open('f1');

		expect(vm.createdUrl).toBeNull();
		expect(vm.copied).toBe(false);
		expect(JSON.stringify(vm.links)).not.toContain('token-1');
	});

	it('sends no password and no limits when they are left empty', async () => {
		const { vm, links } = setup();
		await vm.open('f1');
		await vm.create({ ...EMPTY_LINK_DRAFT, role: 'edit' });
		expect(links.links[0]).toMatchObject({ role: 'edit', expiresAt: null, hasPassword: false, maxDownloads: null });
	});

	it('refuses a draft with a zero or fractional number before sending it', async () => {
		const { vm, links } = setup();
		await vm.open('f1');

		expect(await vm.create({ ...EMPTY_LINK_DRAFT, expiresInDays: 0 })).toBe(false);
		expect(vm.formError).toContain('Expiry');
		expect(await vm.create({ ...EMPTY_LINK_DRAFT, maxDownloads: 1.5 })).toBe(false);
		expect(vm.formError).toContain('download limit');
		expect(links.calls.filter((c) => c.startsWith('createLink'))).toEqual([]);
		expect(linkDraftProblem(EMPTY_LINK_DRAFT)).toBeNull();
	});

	it('shows the new link after a retry of a failed create', async () => {
		const { vm, links } = setup();
		await vm.open('f1');
		links.failNext.set('createLink', new ApiError({ status: 503, code: 'unavailable', title: 'Try again.' }));

		expect(await vm.create(EMPTY_LINK_DRAFT)).toBe(false);
		expect(vm.createdUrl).toBeNull();
		await vm.errors.retry();

		expect(vm.createdUrl).toBe('https://drive.example/s/token-1');
		expect(vm.links).toHaveLength(1);
	});

	it('revokes a link and keeps it listed as revoked', async () => {
		const { vm } = setup();
		await vm.open('f1');
		await vm.create(EMPTY_LINK_DRAFT);

		await vm.revoke(vm.links[0]!);

		expect(vm.links[0]?.revokedAt).toBe('2026-12-04T10:00:00.000Z');
	});

	it('shows a failed copy and keeps the URL to copy by hand', async () => {
		const links = new FakeLinksApi();
		const vm = new LinkManagerVM({
			links,
			clipboard: { writeText: () => Promise.reject(new Error('denied')) },
			origin: 'https://drive.example',
			timers: new FakeTimers()
		});
		await vm.open('f1');
		await vm.create(EMPTY_LINK_DRAFT);

		await vm.copy();

		expect(vm.copied).toBe(false);
		expect(vm.errors.error).not.toBeNull();
		expect(vm.createdUrl).toBe('https://drive.example/s/token-1');
	});
});
