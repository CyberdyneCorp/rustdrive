import { describe, expect, it } from 'vitest';
import { ApiError } from '$lib/models/problem';
import { FakePublicShareApi } from '$lib/models/sharing/FakePublicShareApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { PublicLinkVM } from './PublicLinkVM.svelte';

function setup(api = new FakePublicShareApi()) {
	const saved: Array<{ name: string; text: Promise<string> }> = [];
	const vm = new PublicLinkVM({ api, save: (blob, name) => void saved.push({ name, text: blob.text() }), timers: new FakeTimers() });
	return { api, vm, saved };
}

const names = (vm: PublicLinkVM) => vm.children.map((c) => c.name);

describe('PublicLinkVM', () => {
	it('opens a folder link and browses inside it, and back up', async () => {
		const { api, vm } = setup();
		const reports = api.add(api.root.id, 'folder', 'Reports');
		api.add(reports.id, 'file', 'q1.pdf');
		api.add(api.root.id, 'file', 'notes.txt');

		await vm.open('tok');
		expect(vm.share?.node.name).toBe('Shared folder');
		expect(names(vm)).toEqual(['Reports', 'notes.txt']);
		expect(vm.path.map((n) => n.name)).toEqual(['Shared folder']);

		await vm.openFolder(reports);
		expect(names(vm)).toEqual(['q1.pdf']);
		expect(vm.path.map((n) => n.name)).toEqual(['Shared folder', 'Reports']);

		await vm.openAncestor(0);
		expect(vm.share?.node.id).toBe(api.root.id);
		expect(vm.path.map((n) => n.name)).toEqual(['Shared folder']);
	});

	it('asks for the password before showing anything, then sends it with every request', async () => {
		const api = new FakePublicShareApi('file', 'secret.txt');
		api.password = 'open sesame';
		const { vm, saved } = setup(api);

		await vm.open('tok');
		expect(vm.passwordRequired).toBe(true);
		expect(vm.ready).toBe(true);
		expect(vm.share).toBeNull();
		expect(vm.errors.error).toBeNull();

		await vm.submitPassword('wrong');
		expect(vm.passwordRequired).toBe(true);
		expect(vm.passwordRejected).toBe(true);
		expect(vm.share).toBeNull();

		await vm.submitPassword('open sesame');
		expect(vm.passwordRequired).toBe(false);
		expect(vm.passwordRejected).toBe(false);
		expect(vm.share?.node.name).toBe('secret.txt');

		await vm.download(vm.share!.node);
		expect(api.calls.at(-1)).toBe(`content:${api.root.id}:open sesame`);
		expect(saved.map((s) => s.name)).toEqual(['secret.txt']);
		expect(await saved[0]!.text).toBe('content of secret.txt');
	});

	it('ignores an empty password', async () => {
		const api = new FakePublicShareApi();
		api.password = 'pw';
		const { vm } = setup(api);
		await vm.open('tok');
		const calls = api.calls.length;
		await vm.submitPassword('');
		expect(api.calls).toHaveLength(calls);
	});

	it('shows a gone link as a 410 failure with no node data', async () => {
		const api = new FakePublicShareApi();
		api.gone = true;
		const { vm } = setup(api);

		await vm.open('tok');

		expect(vm.errors.error).toMatchObject({ status: 410, retryable: false });
		expect(vm.share).toBeNull();
		expect(vm.ready).toBe(false);
	});

	it('counts downloads down and stops at the cap', async () => {
		const api = new FakePublicShareApi('file', 'report.pdf');
		api.downloadsLeft = 1;
		const { vm, saved } = setup(api);
		await vm.open('tok');
		expect(vm.canDownload).toBe(true);

		await vm.download(vm.share!.node);
		expect(vm.share?.downloadsLeft).toBe(0);
		expect(vm.canDownload).toBe(false);

		await vm.download(vm.share!.node);
		expect(saved).toHaveLength(1);
		expect(api.calls.filter((c) => c.startsWith('content'))).toHaveLength(1);
	});

	it('pages a long folder', async () => {
		const api = new FakePublicShareApi();
		api.add(api.root.id, 'file', 'a');
		api.add(api.root.id, 'file', 'b');
		api.pageSize = 1;
		const { vm } = setup(api);
		await vm.open('tok');
		expect(names(vm)).toEqual(['a']);

		await vm.loadMore();

		expect(names(vm)).toEqual(['a', 'b']);
		expect(vm.nextPageToken).toBeUndefined();
	});

	it('shows an unknown token as not found', async () => {
		const { vm } = setup();
		await vm.open('nope');
		expect(vm.errors.error?.status).toBe(404);
	});

	it('keeps the listing on a failed download or page and offers a retry inside the page', async () => {
		const api = new FakePublicShareApi();
		const file = api.add(api.root.id, 'file', 'a.txt');
		api.add(api.root.id, 'file', 'b.txt');
		api.pageSize = 1;
		const { vm, saved } = setup(api);
		await vm.open('tok');
		const request = api.request.bind(api);
		let fail = true;
		api.request = async (...args) => {
			if (!fail) return request(...args);
			fail = false;
			throw new ApiError({ status: 503, code: 'unavailable', title: 'Try again shortly.' });
		};

		await vm.download(file);

		expect(vm.errors.error).toBeNull();
		expect(vm.actions.error).toMatchObject({ status: 503, retryable: true });
		expect(names(vm)).toEqual(['a.txt']);

		await vm.actions.retry();
		expect(saved.map((s) => s.name)).toEqual(['a.txt']);
		expect(vm.actions.error).toBeNull();

		const shareLink = api.shareLink.bind(api);
		api.shareLink = async (token, options) => {
			if (options?.pageToken) throw new ApiError({ status: 429, code: 'rate_limited', title: 'Slow down.' });
			return shareLink(token, options);
		};
		await vm.loadMore();
		expect(vm.errors.error).toBeNull();
		expect(vm.actions.error?.status).toBe(429);
		expect(vm.ready).toBe(true);
	});

	it('shows the gone frame when a download finds the link gone', async () => {
		const api = new FakePublicShareApi('file', 'report.pdf');
		const { vm } = setup(api);
		await vm.open('tok');
		api.gone = true;

		await vm.download(vm.share!.node);

		expect(vm.errors.error).toMatchObject({ status: 410, retryable: false });
		expect(vm.actions.error).toBeNull();
	});
});
