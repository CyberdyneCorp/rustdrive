/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeFileRequestUploads } from '$lib/models/sharing/FakeFileRequestUploads';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { PublicUploadVM } from '$lib/viewmodels/public/PublicUploadVM.svelte';
import PublicUploadView from './PublicUploadView.svelte';

const file = (name: string, size: number, type = 'application/pdf') => new File(['x'.repeat(size)], name, { type });

async function setup(limits: Partial<FakeFileRequestUploads['request']> = {}) {
	const uploads = new FakeFileRequestUploads();
	uploads.request = { ...uploads.request, instructions: 'Scans only.', ...limits };
	const vm = new PublicUploadVM({
		anonymous: uploads,
		session: () => Promise.reject(new Error('not used')),
		timers: new FakeTimers()
	});
	await vm.open('tok');
	render(PublicUploadView, { vm });
	return { uploads, vm };
}

describe('PublicUploadView', () => {
	it('shows the request, its limits, and no folder contents', async () => {
		await setup({ maxFileBytes: 2048, maxFiles: 3, allowedMimeTypes: ['application/pdf'] });

		expect(screen.getByRole('heading', { name: 'Tax documents' })).toBeInTheDocument();
		expect(screen.getByText('Scans only.')).toBeInTheDocument();
		const limits = within(screen.getByRole('list', { name: 'Limits' }));
		expect(limits.getByText('Up to 2.0 KB per file')).toBeInTheDocument();
		expect(limits.getByText('Up to 3 files')).toBeInTheDocument();
		expect(limits.getByText('Allowed types: application/pdf')).toBeInTheDocument();
	});

	it('rejects an oversized file before upload and names the limit', async () => {
		const { uploads } = await setup({ maxFileBytes: 5 });
		await userEvent.type(screen.getByLabelText('Your name'), 'Ada');

		await userEvent.upload(screen.getByLabelText('Choose files'), [file('big.pdf', 6), file('ok.pdf', 5)]);

		const rows = await screen.findAllByTestId('upload');
		expect(rows[0]).toHaveAttribute('data-status', 'rejected');
		expect(rows[0]).toHaveTextContent('Larger than the 5 B limit per file.');
		await screen.findByText(/receipt receipt-1/);
		expect(uploads.received.map((u) => u.name)).toEqual(['ok.pdf']);
	});

	it('rejects a file of a type the request does not take, and too many files', async () => {
		const { uploads } = await setup({ maxFiles: 1, allowedMimeTypes: ['image/*'] });
		await userEvent.type(screen.getByLabelText('Your name'), 'Ada');

		await userEvent.upload(screen.getByLabelText('Choose files'), [
			file('notes.txt', 1, 'text/plain'),
			file('a.png', 1, 'image/png'),
			file('b.png', 1, 'image/png')
		]);

		const rows = await screen.findAllByTestId('upload');
		expect(rows[0]).toHaveTextContent('Not an allowed type. Allowed: image/*.');
		expect(rows[2]).toHaveTextContent('This request accepts at most 1 file.');
		await screen.findByText(/receipt receipt-1/);
		expect(uploads.received.map((u) => u.name)).toEqual(['a.png']);
	});

	it('asks for a name before taking files from an anonymous uploader', async () => {
		const { uploads } = await setup();

		await userEvent.upload(screen.getByLabelText('Choose files'), [file('a.pdf', 1)]);

		expect(screen.getByRole('alert')).toHaveTextContent('Enter your name before you add files.');
		expect(screen.getByLabelText('Your name')).toHaveAttribute('aria-invalid', 'true');
		expect(screen.queryByTestId('upload')).toBeNull();
		expect(uploads.received).toEqual([]);
	});

	it('offers a failed upload for retry', async () => {
		const { uploads } = await setup();
		uploads.failNext.push(new TypeError('offline'));
		await userEvent.type(screen.getByLabelText('Your name'), 'Ada');

		await userEvent.upload(screen.getByLabelText('Choose files'), [file('a.pdf', 1)]);
		await userEvent.click(await screen.findByRole('button', { name: 'Retry a.pdf' }));

		await screen.findByText(/receipt receipt-1/);
		expect(uploads.received.map((u) => u.name)).toEqual(['a.pdf']);
	});
});
