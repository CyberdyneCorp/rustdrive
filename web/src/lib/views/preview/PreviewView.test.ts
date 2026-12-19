/** @vitest-environment jsdom */
import { fireEvent, render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeFileContent, FakeObjectUrls, fakePdfLoader } from '$lib/models/preview/FakePreview';
import { FakeThumbnailService } from '$lib/models/thumbnails/FakeThumbnailService';
import { PREVIEW_LIMITS } from '$lib/models/preview/previewType';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { PreviewVM } from '$lib/viewmodels/preview/PreviewVM.svelte';
import PreviewView from './PreviewView.svelte';

const HOSTILE_MARKDOWN = [
	'# Release notes',
	'',
	'<script>window.__pwned = 1</script>',
	'',
	'Inline <img src=x onerror="window.__pwned = 2"> and <iframe src="https://evil.example"></iframe>.',
	'',
	'[click me](javascript:window.__pwned=3)'
].join('\n');

declare global {
	interface Window {
		__pwned?: number;
	}
}

async function openPreview(name: string, body: string, mimeType: string | null) {
	const files = new FakeDriveApi();
	const drive = files.addDrive('D');
	const added = files.addFile(drive.rootId, name, body.length);
	files.files.set(added.id, { ...added, mimeType });
	const content = new FakeFileContent();
	content.set(added.id, body);
	const loadPdf = fakePdfLoader(2);
	const vm = new PreviewVM({
		files,
		content,
		downloader: { download: async () => undefined },
		objectUrls: new FakeObjectUrls(),
		loadPdf,
		timers: new FakeTimers()
	});
	await vm.open(added.id);
	const view = render(PreviewView, { vm, driveId: drive.id });
	return { ...view, vm, loadPdf };
}

describe('PreviewView', () => {
	it('renders Markdown, and a script in it never becomes an element', async () => {
		const { container } = await openPreview('notes.md', HOSTILE_MARKDOWN, 'text/markdown');

		const article = screen.getByTestId('preview-markdown');
		expect(screen.getByRole('heading', { name: 'Release notes' })).toBeInTheDocument();
		expect(container.querySelector('script, img, iframe')).toBeNull();
		expect(article.querySelector('a[href^="javascript:"]')).toBeNull();
		expect(article.textContent).toContain('<script>window.__pwned = 1</script>');
		expect(window.__pwned).toBeUndefined();
	});

	it('shows text as text', async () => {
		const { container } = await openPreview('notes.txt', '<script>window.__pwned = 4</script>', 'text/plain');

		expect(screen.getByTestId('preview-text').textContent).toBe('<script>window.__pwned = 4</script>');
		expect(container.querySelector('script')).toBeNull();
	});

	it('shows an image from its object URL', async () => {
		await openPreview('photo.png', 'png', 'image/png');

		expect(screen.getByTestId('preview-image')).toHaveAttribute('src', 'blob:fake/1');
		expect(screen.getByRole('img', { name: 'photo.png' })).toBeInTheDocument();
	});

	it('offers only the details and a download for HTML', async () => {
		const { container } = await openPreview('page.html', '<script>window.__pwned = 5</script>', 'text/html');

		expect(screen.getByTestId('preview-none')).toHaveTextContent('There is no preview for this type of file.');
		expect(screen.getByRole('button', { name: 'Download' })).toBeInTheDocument();
		expect(screen.getByRole('link', { name: 'Back' })).toHaveAttribute('href', '/drives/drive-1/folders/root-of-drive-1');
		expect(container.querySelector('script, iframe')).toBeNull();
	});

	it('pages through a PDF', async () => {
		const { loadPdf } = await openPreview('report.pdf', '%PDF-1.7', 'application/pdf');

		expect(screen.getByTestId('pdf-page')).toHaveTextContent('Page 1 of 2');
		expect(screen.getByRole('button', { name: 'Previous page' })).toBeDisabled();
		await userEvent.click(screen.getByRole('button', { name: 'Next page' }));

		expect(screen.getByTestId('pdf-page')).toHaveTextContent('Page 2 of 2');
		expect(screen.getByRole('button', { name: 'Next page' })).toBeDisabled();
		expect(screen.getByRole('img', { name: 'Page 2 of 2 of report.pdf' })).toBeInTheDocument();
		expect(loadPdf.opened[0]!.renders).toEqual([1, 2]);
	});

	it('says when a PDF page cannot be shown', async () => {
		const { loadPdf } = await openPreview('report.pdf', '%PDF-1.7', 'application/pdf');
		loadPdf.opened[0]!.brokenPages.add(2);

		await userEvent.click(screen.getByRole('button', { name: 'Next page' }));

		expect(await screen.findByRole('alert')).toHaveTextContent('This page could not be shown.');
	});

	describe('thumbnail', () => {
		/** A photo with a thumbnail; its content read waits until `release` when `hold` is set. */
		async function photo(size: number, hold: boolean) {
			const files = new FakeDriveApi();
			const drive = files.addDrive('D');
			const added = files.addFile(drive.rootId, 'beach.jpg', size);
			files.files.set(added.id, { ...added, mimeType: 'image/jpeg', hasThumbnail: true });
			const content = new FakeFileContent();
			content.set(added.id, 'full jpeg');
			let release: () => void = () => undefined;
			const held = hold ? new Promise<void>((resolve) => (release = resolve)) : Promise.resolve();
			const thumbnails = new FakeThumbnailService();
			thumbnails.ready(added.id);
			const vm = new PreviewVM({
				files,
				content: { read: async (id, options) => (await held, content.read(id, options)) },
				downloader: { download: async () => undefined },
				objectUrls: new FakeObjectUrls(),
				loadPdf: fakePdfLoader(1),
				thumbnails,
				timers: new FakeTimers()
			});
			const opening = vm.open(added.id);
			render(PreviewView, { vm, driveId: drive.id });
			await new Promise((resolve) => setTimeout(resolve, 0));
			return { vm, opening, release };
		}

		it('shows the thumbnail, named by the file, while the original loads', async () => {
			const { opening, release } = await photo(2048, true);

			const placeholder = await screen.findByTestId('preview-thumbnail');
			expect(placeholder).toHaveAttribute('alt', 'beach.jpg');
			expect(screen.getByRole('img', { name: 'beach.jpg' })).toBe(placeholder);
			expect(screen.getByText('Loading preview')).toBeInTheDocument();

			release();
			await opening;
			expect(await screen.findByTestId('preview-image')).toBeInTheDocument();
			expect(screen.queryByTestId('preview-thumbnail')).toBeNull();
		});

		it('keeps the thumbnail with a note and the download when the original is over the limit', async () => {
			await photo(PREVIEW_LIMITS.image + 1, false);

			const picture = await screen.findByTestId('preview-thumbnail');
			expect(picture).toHaveAttribute('alt', 'beach.jpg');
			expect(screen.getByTestId('preview-none')).toHaveTextContent('This is a reduced picture: the file is too large to preview.');
			expect(screen.getByRole('button', { name: 'Download' })).toBeInTheDocument();
		});

		it('says only that the file is too large once the thumbnail fails to decode', async () => {
			await photo(PREVIEW_LIMITS.image + 1, false);

			await fireEvent.error(await screen.findByTestId('preview-thumbnail'));

			expect(screen.queryByTestId('preview-thumbnail')).toBeNull();
			expect(screen.getByTestId('preview-none')).toHaveTextContent('This file is too large to preview.');
		});
	});
});
