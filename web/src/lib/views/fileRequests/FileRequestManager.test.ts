/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { FakeFileRequestsApi } from '$lib/models/sharing/FakeFileRequestsApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { FileRequestManagerVM } from '$lib/viewmodels/fileRequests/FileRequestManagerVM.svelte';
import FileRequestManager from './FileRequestManager.svelte';

describe('FileRequestManager', () => {
	it('creates a request, shows its link with a copy action and lists it', async () => {
		const requests = new FakeFileRequestsApi();
		const copied: string[] = [];
		const vm = new FileRequestManagerVM({
			requests,
			clipboard: { writeText: async (text) => void copied.push(text) },
			origin: 'https://drive.example',
			timers: new FakeTimers()
		});
		await vm.open('folder-a');
		render(FileRequestManager, { vm, folderName: 'A', onClose: vi.fn() });
		expect(screen.getByRole('dialog', { name: 'File requests for “A”' })).toBeInTheDocument();
		expect(screen.getByText('This folder has no file requests.')).toBeInTheDocument();

		await userEvent.type(screen.getByLabelText('Title'), 'Receipts');
		await userEvent.type(screen.getByLabelText('Largest file (MB)'), '10');
		await userEvent.type(screen.getByLabelText(/Allowed types/), 'application/pdf');
		await userEvent.click(screen.getByLabelText('Uploaders must sign in'));
		await userEvent.click(screen.getByRole('button', { name: 'Create request' }));

		expect(await screen.findByLabelText('Request link')).toHaveValue('https://drive.example/r/token-1');
		await userEvent.click(screen.getByRole('button', { name: 'Copy link' }));
		expect(copied).toEqual(['https://drive.example/r/token-1']);
		const row = screen.getByTestId('file-request');
		expect(row).toHaveTextContent('Receipts');
		expect(row).toHaveTextContent('Open');
		expect(row).toHaveTextContent('0 uploads');
		expect(requests.requests[0]).toMatchObject({ maxFileBytes: 10 * 1024 * 1024, allowedMimeTypes: ['application/pdf'], requireSignIn: true });

		await userEvent.click(screen.getByRole('button', { name: 'Close Receipts' }));
		await vi.waitFor(() => expect(screen.getByTestId('file-request')).toHaveTextContent('Closed'));
	});

	it('shows a form error instead of sending a bad type', async () => {
		const requests = new FakeFileRequestsApi();
		const vm = new FileRequestManagerVM({ requests, clipboard: { writeText: async () => undefined }, origin: 'https://x', timers: new FakeTimers() });
		await vm.open('folder-a');
		render(FileRequestManager, { vm, folderName: 'A', onClose: vi.fn() });

		await userEvent.type(screen.getByLabelText('Title'), 'T');
		await userEvent.type(screen.getByLabelText(/Allowed types/), 'pdf');
		await userEvent.click(screen.getByRole('button', { name: 'Create request' }));

		expect(await screen.findByRole('alert')).toHaveTextContent('"pdf" is not a file type');
		expect(requests.requests).toEqual([]);
	});
});
