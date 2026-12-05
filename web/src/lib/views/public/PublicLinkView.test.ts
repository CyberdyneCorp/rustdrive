/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { ApiError } from '$lib/models/problem';
import { FakePublicShareApi } from '$lib/models/sharing/FakePublicShareApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { PublicLinkVM } from '$lib/viewmodels/public/PublicLinkVM.svelte';
import PublicLinkView from './PublicLinkView.svelte';

function setup(api: FakePublicShareApi) {
	const saved: string[] = [];
	const vm = new PublicLinkVM({ api, save: (_blob, name) => void saved.push(name), timers: new FakeTimers() });
	return { vm, saved };
}

describe('PublicLinkView', () => {
	it('asks for the password first, shows no file name until it is right, then the folder', async () => {
		const api = new FakePublicShareApi('folder', 'Tax 2026');
		api.add(api.root.id, 'file', 'receipt.pdf');
		api.password = 'pw';
		const { vm } = setup(api);
		await vm.open('tok');
		render(PublicLinkView, { vm });

		const field = screen.getByLabelText('Password');
		expect(field).toHaveFocus();
		expect(document.body).not.toHaveTextContent('Tax 2026');
		expect(document.body).not.toHaveTextContent('receipt.pdf');
		expect(screen.getByRole('button', { name: 'Open' })).toBeDisabled();

		await userEvent.type(field, 'nope');
		await userEvent.click(screen.getByRole('button', { name: 'Open' }));
		expect(await screen.findByRole('alert')).toHaveTextContent('That password is not right.');
		expect(screen.getByLabelText('Password')).toHaveAttribute('aria-invalid', 'true');
		expect(document.body).not.toHaveTextContent('receipt.pdf');

		await userEvent.clear(screen.getByLabelText('Password'));
		await userEvent.type(screen.getByLabelText('Password'), 'pw{Enter}');

		expect(await screen.findByRole('heading', { name: 'Tax 2026' })).toBeInTheDocument();
		expect(screen.getByText('📄 receipt.pdf')).toBeInTheDocument();
		expect(screen.queryByLabelText('Password')).toBeNull();
	});

	it('opens a subfolder, goes back through the path, and downloads a file', async () => {
		const api = new FakePublicShareApi('folder', 'Shared');
		const inner = api.add(api.root.id, 'folder', 'Inner');
		api.add(inner.id, 'file', 'deep.txt');
		const { vm, saved } = setup(api);
		await vm.open('tok');
		render(PublicLinkView, { vm });

		await userEvent.click(screen.getByRole('button', { name: '📁 Inner' }));
		expect(await screen.findByRole('heading', { name: 'Inner' })).toBeInTheDocument();
		await userEvent.click(screen.getByRole('button', { name: 'Download deep.txt' }));
		expect(saved).toEqual(['deep.txt']);

		await userEvent.click(screen.getByRole('button', { name: 'Shared' }));
		expect(await screen.findByRole('heading', { name: 'Shared' })).toBeInTheDocument();
	});

	it('disables downloads once the link has none left', async () => {
		const api = new FakePublicShareApi('file', 'report.pdf');
		api.downloadsLeft = 0;
		const { vm } = setup(api);
		await vm.open('tok');
		render(PublicLinkView, { vm });

		expect(screen.getByText('This link has no downloads left.')).toBeInTheDocument();
		expect(screen.getByRole('button', { name: 'Download report.pdf' })).toBeDisabled();
	});

	it('shows a failed download inside the page and keeps the listing', async () => {
		const api = new FakePublicShareApi('folder', 'Shared');
		api.add(api.root.id, 'file', 'a.txt');
		const { vm, saved } = setup(api);
		await vm.open('tok');
		const request = api.request.bind(api);
		let fail = true;
		api.request = async (...args) => {
			if (!fail) return request(...args);
			fail = false;
			throw new ApiError({ status: 503, code: 'unavailable', title: 'Try again shortly.' });
		};
		render(PublicLinkView, { vm });

		await userEvent.click(screen.getByRole('button', { name: 'Download a.txt' }));

		expect(await screen.findByRole('alert')).toHaveTextContent('Try again shortly.');
		expect(screen.getByRole('heading', { name: 'Shared' })).toBeInTheDocument();
		await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
		expect(saved).toEqual(['a.txt']);
		expect(screen.queryByRole('alert')).toBeNull();
	});
});
