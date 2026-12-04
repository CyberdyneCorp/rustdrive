import { describe, expect, it, vi } from 'vitest';
import { ApiError } from '$lib/models/problem';
import { FakeFileRequestUploads } from '$lib/models/sharing/FakeFileRequestUploads';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { PublicUploadVM, type UploadSession } from './PublicUploadVM.svelte';

const file = (name: string, size: number, type = 'application/pdf') => new File(['x'.repeat(size)], name, { type });

function setup(session?: Partial<UploadSession>) {
	const anonymous = new FakeFileRequestUploads();
	const signedIn = new FakeFileRequestUploads();
	const signIns: number[] = [];
	const loadSession = vi.fn(
		async (): Promise<UploadSession> => ({
			signedIn: false,
			uploads: signedIn,
			startSignIn: async () => void signIns.push(1),
			...session
		})
	);
	const vm = new PublicUploadVM({ anonymous, session: loadSession, timers: new FakeTimers() });
	return { anonymous, signedIn, signIns, loadSession, vm };
}

const statuses = (vm: PublicUploadVM) => vm.items.map((item) => `${item.name}:${item.status}`);

describe('PublicUploadVM', () => {
	it('uploads two allowed files anonymously, one request each, with a receipt each', async () => {
		const { vm, anonymous, loadSession } = setup();
		await vm.open('tok');
		expect(vm.request?.title).toBe('Tax documents');

		vm.uploaderName = ' Ada ';
		vm.add([file('a.pdf', 3), file('b.pdf', 4)]);

		await vi.waitFor(() => expect(statuses(vm)).toEqual(['a.pdf:done', 'b.pdf:done']));
		expect(anonymous.received).toEqual([
			{ token: 'tok', name: 'a.pdf', uploaderName: 'Ada', size: 3 },
			{ token: 'tok', name: 'b.pdf', uploaderName: 'Ada', size: 4 }
		]);
		expect(vm.receipts.map((item) => item.receipt?.id)).toEqual(['receipt-1', 'receipt-2']);
		expect(loadSession).not.toHaveBeenCalled();
	});

	it('asks an anonymous uploader for a name before taking files', async () => {
		const { vm, anonymous } = setup();
		await vm.open('tok');

		vm.add([file('a.pdf', 1)]);

		expect(vm.nameMissing).toBe(true);
		expect(vm.items).toEqual([]);
		expect(anonymous.received).toEqual([]);
	});

	it('refuses files over the limits before upload and still sends the rest', async () => {
		const { vm, anonymous } = setup();
		anonymous.request = { ...anonymous.request, maxFileBytes: 5, maxFiles: 2, allowedMimeTypes: ['application/pdf'] };
		await vm.open('tok');
		vm.uploaderName = 'Ada';

		vm.add([file('big.pdf', 6), file('page.html', 1, 'text/html'), file('a.pdf', 1), file('b.pdf', 1), file('c.pdf', 1)]);

		await vi.waitFor(() => expect(anonymous.received.map((u) => u.name)).toEqual(['a.pdf', 'b.pdf']));
		expect(vm.items.map((item) => [item.name, item.status, item.violation?.kind])).toEqual([
			['big.pdf', 'rejected', 'too-large'],
			['page.html', 'rejected', 'type-not-allowed'],
			['a.pdf', 'done', undefined],
			['b.pdf', 'done', undefined],
			['c.pdf', 'rejected', 'too-many']
		]);
	});

	it('shows an upload in progress, then offers a failed one for retry and re-sends it whole', async () => {
		const { vm, anonymous } = setup();
		await vm.open('tok');
		vm.uploaderName = 'Ada';
		anonymous.hold = true;
		anonymous.failNext.push(new ApiError({ status: 429, code: 'rate_limited', title: 'Too many uploads.' }, 3));

		vm.add([file('a.pdf', 3)]);
		await vi.waitFor(() => expect(statuses(vm)).toEqual(['a.pdf:uploading']));
		anonymous.release();

		await vi.waitFor(() => expect(statuses(vm)).toEqual(['a.pdf:failed']));
		expect(vm.items[0]?.failure).toBe('Too many uploads.');

		vm.retry(vm.items[0]!);
		await vi.waitFor(() => expect(statuses(vm)).toEqual(['a.pdf:done']));
		expect(anonymous.received).toEqual([{ token: 'tok', name: 'a.pdf', uploaderName: 'Ada', size: 3 }]);
	});

	it('a failed upload no longer counts against the limits', async () => {
		const { vm, anonymous } = setup();
		anonymous.request = { ...anonymous.request, maxFiles: 1 };
		await vm.open('tok');
		vm.uploaderName = 'Ada';
		anonymous.failNext.push(new TypeError('offline'));

		vm.add([file('a.pdf', 1)]);
		await vi.waitFor(() => expect(statuses(vm)).toEqual(['a.pdf:failed']));
		vm.add([file('b.pdf', 1)]);

		await vi.waitFor(() => expect(statuses(vm)).toEqual(['a.pdf:failed', 'b.pdf:done']));
	});

	it('checks a failed upload against the limits again before retrying it', async () => {
		const { vm, anonymous } = setup();
		anonymous.request = { ...anonymous.request, maxFiles: 1 };
		await vm.open('tok');
		vm.uploaderName = 'Ada';
		anonymous.failNext.push(new TypeError('offline'));
		vm.add([file('a.pdf', 1)]);
		await vi.waitFor(() => expect(statuses(vm)).toEqual(['a.pdf:failed']));
		vm.add([file('b.pdf', 1)]);
		await vi.waitFor(() => expect(statuses(vm)).toEqual(['a.pdf:failed', 'b.pdf:done']));

		vm.retry(vm.items[0]!);

		expect(vm.items[0]).toMatchObject({ status: 'rejected', violation: { kind: 'too-many', maxFiles: 1 } });
		expect(vm.items[0]?.failure).toBeUndefined();
		expect(anonymous.received.map((u) => u.name)).toEqual(['b.pdf']);
	});

	it('starts the sign-in flow when the request requires it and the visitor has no session', async () => {
		const { vm, anonymous, signIns } = setup();
		anonymous.unauthenticated = true;

		await vm.open('tok');

		expect(vm.signingIn).toBe(true);
		expect(vm.ready).toBe(true);
		expect(vm.request).toBeNull();
		expect(signIns).toEqual([1]);
		expect(vm.errors.error).toBeNull();
	});

	it('uploads with the user token, and without a name, once signed in', async () => {
		const signedIn = new FakeFileRequestUploads();
		signedIn.request = { ...signedIn.request, requireSignIn: true };
		const { vm, anonymous, signIns } = setup({ signedIn: true, uploads: signedIn });
		anonymous.unauthenticated = true;

		await vm.open('tok');
		expect(vm.signedIn).toBe(true);
		expect(vm.request?.requireSignIn).toBe(true);

		vm.add([file('a.pdf', 2)]);

		await vi.waitFor(() => expect(statuses(vm)).toEqual(['a.pdf:done']));
		expect(signedIn.received).toEqual([{ token: 'tok', name: 'a.pdf', uploaderName: undefined, size: 2 }]);
		expect(anonymous.received).toEqual([]);
		expect(signIns).toEqual([]);
	});

	it('shows a closed request as gone', async () => {
		const { vm, anonymous } = setup();
		vi.spyOn(anonymous, 'open').mockRejectedValue(new ApiError({ status: 410, code: 'link_gone', title: 'Gone.' }));

		await vm.open('tok');

		expect(vm.errors.error?.status).toBe(410);
		expect(vm.ready).toBe(false);
	});
});
