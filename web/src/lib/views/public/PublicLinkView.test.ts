/** @vitest-environment jsdom */
import { fireEvent, render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { ApiError } from '$lib/models/problem';
import { FakeObjectUrls } from '$lib/models/preview/FakePreview';
import { FakePublicShareApi } from '$lib/models/sharing/FakePublicShareApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { PublicLinkVM } from '$lib/viewmodels/public/PublicLinkVM.svelte';
import PublicLinkView from './PublicLinkView.svelte';

function setup(api: FakePublicShareApi) {
	const saved: string[] = [];
	const objectUrls = new FakeObjectUrls();
	const vm = new PublicLinkVM({ api, save: (_blob, name) => void saved.push(name), objectUrls, timers: new FakeTimers() });
	return { vm, saved, objectUrls };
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
		expect(screen.getByText('receipt.pdf')).toBeInTheDocument();
		expect(screen.queryByLabelText('Password')).toBeNull();
	});

	it('opens a subfolder, goes back through the path, and downloads a file', async () => {
		const api = new FakePublicShareApi('folder', 'Shared');
		const inner = api.add(api.root.id, 'folder', 'Inner');
		api.add(inner.id, 'file', 'deep.txt');
		const { vm, saved } = setup(api);
		await vm.open('tok');
		render(PublicLinkView, { vm });

		await userEvent.click(screen.getByRole('button', { name: 'Inner' }));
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

	describe('thumbnails', () => {
		/** jsdom has no IntersectionObserver, so every box counts as on screen; lets requests answer. */
		const answered = () => new Promise((resolve) => setTimeout(resolve, 0));

		it('shows the photos of a link without a cap, decoratively and with the password', async () => {
			const api = new FakePublicShareApi('folder', 'Holiday');
			const photo = api.addPhoto(api.root.id, 'beach.jpg');
			api.add(api.root.id, 'file', 'notes.txt');
			api.password = 'pw';
			const { vm } = setup(api);
			await vm.open('tok');
			await vm.submitPassword('pw');
			const { container } = render(PublicLinkView, { vm });
			await answered();

			const img = await vi.waitFor(() => {
				const found = container.querySelector('[data-testid="thumbnail"] img');
				if (!found) throw new Error('no picture yet');
				return found;
			});
			expect(img).toHaveAttribute('alt', '');
			await fireEvent.load(img);
			expect(screen.queryAllByRole('img')).toEqual([]);
			expect(api.calls.filter((call) => call.startsWith('thumbnail:'))).toEqual([`thumbnail:${photo.id}:pw`]);
			// The names and actions read as without thumbnails, and a view is no download.
			expect(screen.getByText('beach.jpg')).toBeInTheDocument();
			expect(screen.getByRole('button', { name: 'Download beach.jpg' })).toBeEnabled();
			expect(api.calls.some((call) => call.startsWith('content:'))).toBe(false);
		});

		it('shows icons only on a link with a download cap, and asks for nothing', async () => {
			const api = new FakePublicShareApi('folder', 'Holiday');
			api.addPhoto(api.root.id, 'beach.jpg');
			api.downloadsLeft = 3;
			const { vm } = setup(api);
			await vm.open('tok');
			const { container } = render(PublicLinkView, { vm });
			await answered();

			expect(container.querySelector('[data-testid="thumbnail"]')).toBeNull();
			expect(container.querySelector('.type-icon[data-type="image"]')).not.toBeNull();
			expect(api.calls.filter((call) => call.startsWith('thumbnail:'))).toEqual([]);
		});

		it('shows the picture of a linked photo above its details', async () => {
			const api = new FakePublicShareApi('file', 'portrait.jpg');
			api.nodes.set(api.root.id, { ...api.root, mimeType: 'image/jpeg', hasThumbnail: true });
			const { vm } = setup(api);
			await vm.open('tok');
			const { container } = render(PublicLinkView, { vm });
			await answered();

			const img = await vi.waitFor(() => {
				const found = container.querySelector('.picture [data-testid="thumbnail"] img');
				if (!found) throw new Error('no picture yet');
				return found;
			});
			expect(img).toHaveAttribute('alt', '');
			expect(screen.getByRole('heading', { name: 'portrait.jpg' })).toBeInTheDocument();
		});

		it('stops asking for the folder left', async () => {
			const api = new FakePublicShareApi('folder', 'Holiday');
			const inner = api.add(api.root.id, 'folder', 'Inner');
			const photo = api.addPhoto(api.root.id, 'beach.jpg');
			const { vm, objectUrls } = setup(api);
			await vm.open('tok');
			render(PublicLinkView, { vm });
			await answered();
			expect(vm.thumbnails.url(photo.id)).toMatch(/^blob:/);

			await vm.openFolder(inner);

			expect(vm.thumbnails.url(photo.id)).toBeUndefined();
			expect(objectUrls.live.size).toBe(0);
		});
	});
});
