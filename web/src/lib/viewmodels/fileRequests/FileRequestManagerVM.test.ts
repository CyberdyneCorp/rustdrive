import { describe, expect, it } from 'vitest';
import { ApiError } from '$lib/models/problem';
import { FakeFileRequestsApi } from '$lib/models/sharing/FakeFileRequestsApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import {
	EMPTY_FILE_REQUEST_DRAFT,
	FileRequestManagerVM,
	fileRequestDraftProblem,
	parseMimeTypes
} from './FileRequestManagerVM.svelte';

const NOW = Date.parse('2026-12-04T10:00:00Z');

function setup() {
	const requests = new FakeFileRequestsApi();
	const copied: string[] = [];
	const vm = new FileRequestManagerVM({
		requests,
		clipboard: { writeText: async (text) => void copied.push(text) },
		origin: 'https://drive.example',
		now: () => NOW,
		timers: new FakeTimers()
	});
	return { requests, copied, vm };
}

describe('FileRequestManagerVM', () => {
	it('creates a request, shows its link with a copy action and lists it', async () => {
		const { vm, requests, copied } = setup();
		await vm.open('folder-a');

		const created = await vm.create({
			...EMPTY_FILE_REQUEST_DRAFT,
			title: ' Receipts ',
			instructions: 'PDF only',
			maxFileMegabytes: 2,
			maxFiles: 5,
			maxTotalMegabytes: 0.5,
			allowedTypes: 'application/pdf,  image/*',
			requireSignIn: true,
			expiresInDays: 3
		});

		expect(created).toBe(true);
		expect(vm.createdUrl).toBe('https://drive.example/r/token-1');
		expect(requests.requests[0]).toMatchObject({
			folderId: 'folder-a',
			title: 'Receipts',
			instructions: 'PDF only',
			maxFileBytes: 2 * 1024 * 1024,
			maxFiles: 5,
			maxTotalBytes: 512 * 1024,
			allowedMimeTypes: ['application/pdf', 'image/*'],
			requireSignIn: true,
			expiresAt: '2026-12-07T10:00:00.000Z'
		});
		expect(vm.requests.map((r) => r.title)).toEqual(['Receipts']);

		await vm.copy();
		expect(copied).toEqual(['https://drive.example/r/token-1']);
		vm.forgetCreated();
		expect(vm.createdUrl).toBeNull();
	});

	it('validates the form before sending it', async () => {
		const { vm, requests } = setup();
		await vm.open('folder-a');

		expect(await vm.create(EMPTY_FILE_REQUEST_DRAFT)).toBe(false);
		expect(vm.formError).toBe('Give the request a title.');
		expect(requests.calls.some((c) => c.startsWith('create'))).toBe(false);

		const titled = { ...EMPTY_FILE_REQUEST_DRAFT, title: 'T' };
		expect(fileRequestDraftProblem({ ...titled, maxFileMegabytes: 0 })).toContain('Size limits');
		expect(fileRequestDraftProblem({ ...titled, maxFiles: 2.5 })).toContain('file limit');
		expect(fileRequestDraftProblem({ ...titled, expiresInDays: -1 })).toContain('Expiry');
		expect(fileRequestDraftProblem({ ...titled, allowedTypes: 'pdf' })).toContain('"pdf" is not a file type');
		expect(fileRequestDraftProblem({ ...titled, allowedTypes: 'text/plain image/*' })).toBeNull();
		expect(parseMimeTypes(' a/b, c/d  e/* ')).toEqual(['a/b', 'c/d', 'e/*']);
	});

	it('lists requests with their status, closes and deletes them', async () => {
		const { vm, requests } = setup();
		await requests.createFileRequest('folder-a', { title: 'Old', expiresAt: '2026-12-01T00:00:00Z' });
		await requests.createFileRequest('folder-a', { title: 'Open' });
		await requests.createFileRequest('folder-b', { title: 'Elsewhere' });
		await vm.open('folder-a');

		expect(vm.requests.map((r) => [r.title, vm.status(r)])).toEqual([
			['Open', 'open'],
			['Old', 'expired']
		]);

		await vm.close(vm.requests[0]!);
		expect(vm.status(vm.requests[0]!)).toBe('closed');

		await vm.remove(vm.requests[1]!);
		expect(vm.requests.map((r) => r.title)).toEqual(['Open']);
	});

	it('keeps the list when a change fails', async () => {
		const { vm, requests } = setup();
		await requests.createFileRequest('folder-a', { title: 'Open' });
		await vm.open('folder-a');
		requests.failNext.set('deleteFileRequest', new ApiError({ status: 403, code: 'forbidden', title: 'Not allowed.' }));

		await vm.remove(vm.requests[0]!);

		expect(vm.requests).toHaveLength(1);
		expect(vm.errors.error?.title).toBe('Not allowed.');
	});
});
