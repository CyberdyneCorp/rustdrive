import { describe, expect, it } from 'vitest';
import type { Change } from '$lib/models/changes/ChangesApi';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import type { DriveFile } from '$lib/models/drive/types';
import { FakeFileContent, FakeObjectUrls, fakePdfLoader } from '$lib/models/preview/FakePreview';
import { PREVIEW_LIMITS } from '$lib/models/preview/previewType';
import { ApiError } from '$lib/models/problem';
import { FakeThumbnailService } from '$lib/models/thumbnails/FakeThumbnailService';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { PreviewVM } from './PreviewVM.svelte';

function setup() {
	const files = new FakeDriveApi();
	const drive = files.addDrive('D');
	const content = new FakeFileContent();
	const urls = new FakeObjectUrls();
	const loadPdf = fakePdfLoader(3);
	const downloads: string[] = [];
	const vm = new PreviewVM({
		files,
		content,
		downloader: { download: async (id, name) => void downloads.push(`${id}:${name}`) },
		objectUrls: urls,
		loadPdf,
		timers: new FakeTimers()
	});
	/** Adds a file with `body` as its content. */
	const add = (name: string, body: string, mimeType: string | null = null): DriveFile => {
		const added = files.addFile(drive.rootId, name, new TextEncoder().encode(body).length);
		const file = { ...added, mimeType };
		files.files.set(file.id, file);
		content.set(file.id, body, 'application/octet-stream');
		return file;
	};
	return { files, content, urls, loadPdf, downloads, vm, add };
}

describe('PreviewVM type routing', () => {
	it.each([
		['photo.png', 'image/png', 'image'],
		['song.mp3', 'audio/mpeg', 'audio'],
		['clip.mp4', 'video/mp4', 'video']
	] as const)('shows %s through an object URL of the allow-listed type', async (name, mime, kind) => {
		const { vm, add, urls } = setup();
		await vm.open(add(name, 'bytes', mime).id);

		expect(vm.content).toEqual({ kind, url: 'blob:fake/1' });
		expect(urls.live.get('blob:fake/1')?.type).toBe(mime);
	});

	it('shows text as text', async () => {
		const { vm, add } = setup();
		await vm.open(add('notes.txt', '<b>not bold</b>', 'text/plain').id);

		expect(vm.content).toEqual({ kind: 'text', text: '<b>not bold</b>' });
	});

	it('renders Markdown with raw HTML escaped', async () => {
		const { vm, add } = setup();
		await vm.open(add('README.md', '# Hi\n\n<script>alert(1)</script>').id);

		expect(vm.content?.kind).toBe('markdown');
		const html = vm.content?.kind === 'markdown' ? vm.content.html : '';
		expect(html).toContain('<h1>Hi</h1>');
		expect(html).not.toContain('<script');
	});

	it('opens a PDF and pages through it within its bounds', async () => {
		const { vm, add, loadPdf } = setup();
		await vm.open(add('report.pdf', '%PDF-1.7 ...', 'application/pdf').id);

		expect(vm.content).toEqual({ kind: 'pdf', document: loadPdf.opened[0] });
		expect(vm.pageCount).toBe(3);
		expect([vm.page, vm.canPreviousPage, vm.canNextPage]).toEqual([1, false, true]);
		vm.previousPage();
		vm.nextPage();
		vm.nextPage();
		vm.nextPage();
		expect([vm.page, vm.canNextPage]).toEqual([3, false]);
	});

	it('offers a download for a PDF that does not parse', async () => {
		const { vm, add } = setup();
		await vm.open(add('broken.pdf', 'not a pdf', 'application/pdf').id);

		expect(vm.content).toEqual({ kind: 'none', reason: 'unreadable' });
		expect(vm.errors.error).toBeNull();
	});

	it.each([
		['page.html', 'text/html'],
		['logo.svg', 'image/svg+xml'],
		['archive.zip', 'application/zip']
	])('never previews %s and does not even download it', async (name, mime) => {
		const { vm, add, content } = setup();
		await vm.open(add(name, '<script>alert(1)</script>', mime).id);

		expect(vm.content).toEqual({ kind: 'none', reason: 'unsupported' });
		expect(content.reads).toEqual([]);
	});

	it('does not download a file over the kind limit', async () => {
		const { vm, add, files, content } = setup();
		const file = add('huge.txt', 'x', 'text/plain');
		files.files.set(file.id, { ...file, size: PREVIEW_LIMITS.text + 1 });

		await vm.open(file.id);

		expect(vm.content).toEqual({ kind: 'none', reason: 'tooLarge' });
		expect(content.reads).toEqual([]);
	});

	it('offers a download when the content outgrew the size the file had when it was read', async () => {
		const { vm, add, content } = setup();
		const file = add('notes.txt', 'small', 'text/plain');
		content.set(file.id, 'x'.repeat(PREVIEW_LIMITS.text + 1));

		await vm.open(file.id);

		expect(vm.content).toEqual({ kind: 'none', reason: 'tooLarge' });
		expect(vm.errors.error).toBeNull();
	});
});

describe('PreviewVM lifecycle', () => {
	it('shows not found for a missing or unreadable file', async () => {
		const { vm } = setup();
		await vm.open('nope');

		expect(vm.notFound).toBe(true);
		expect(vm.file).toBeNull();
		expect(vm.errors.error).toBeNull();
	});

	it('presents a failed download and keeps the file details', async () => {
		const { vm, add, content } = setup();
		const file = add('notes.txt', 'hello', 'text/plain');
		content.read = async () => {
			throw new ApiError({ status: 503, code: 'unavailable', title: 'Try again later.' });
		};

		await vm.open(file.id);

		expect(vm.file?.name).toBe('notes.txt');
		expect(vm.content).toBeNull();
		expect(vm.errors.error).toMatchObject({ title: 'Try again later.', retryable: true });
	});

	it('releases the object URL and the PDF when another file opens or it closes', async () => {
		const { vm, add, urls, loadPdf } = setup();
		const image = add('a.png', 'png', 'image/png');
		const pdf = add('b.pdf', '%PDF-1.7', 'application/pdf');

		await vm.open(image.id);
		await vm.open(pdf.id);
		expect(urls.revoked).toEqual(['blob:fake/1']);
		expect(vm.content?.kind).toBe('pdf');

		vm.close();
		expect(loadPdf.opened[0]!.destroyed).toBe(true);
		expect(vm.content).toBeNull();
		expect(urls.live.size).toBe(0);
	});

	it('drops a load that a newer open superseded and releases what it made', async () => {
		const { vm, add, urls, content } = setup();
		const slow = add('slow.png', 'png', 'image/png');
		const fast = add('fast.txt', 'fast', 'text/plain');
		const read = content.read.bind(content);
		const gates = new Map<string, () => void>();
		// Each read waits for its gate; it ignores the abort signal, so the slow load still
		// produces an object URL to release.
		content.read = async (id, options) => {
			await new Promise<void>((resolve) => gates.set(id, resolve));
			return read(id, options);
		};

		const first = vm.open(slow.id);
		await waitUntil(() => gates.has(slow.id));
		const second = vm.open(fast.id);
		await waitUntil(() => gates.has(fast.id));
		gates.get(slow.id)!();
		await first;
		// The superseded load ending does not end the newer one's loading state.
		expect([vm.loading, vm.content]).toEqual([true, null]);
		gates.get(fast.id)!();
		await second;
		expect(vm.loading).toBe(false);

		expect(vm.file?.id).toBe(fast.id);
		expect(vm.content).toEqual({ kind: 'text', text: 'fast' });
		expect(urls.live.size).toBe(0);
		expect(vm.errors.error).toBeNull();
	});

	it('downloads the shown file', async () => {
		const { vm, add, downloads } = setup();
		const file = add('notes.txt', 'hello', 'text/plain');
		await vm.open(file.id);

		await vm.download();

		expect(downloads).toEqual([`${file.id}:notes.txt`]);
	});

	it('shows a PDF page that fails to render as failed, until a page renders', async () => {
		const { vm, add, loadPdf } = setup();
		await vm.open(add('report.pdf', '%PDF-1.7', 'application/pdf').id);
		const canvas = {} as HTMLCanvasElement;
		loadPdf.opened[0]!.brokenPages.add(2);

		await vm.renderPage(canvas);
		expect(vm.pageFailed).toBe(false);
		vm.nextPage();
		await vm.renderPage(canvas);
		expect(vm.pageFailed).toBe(true);
		vm.nextPage();
		await vm.renderPage(canvas);

		expect(vm.pageFailed).toBe(false);
		expect(loadPdf.opened[0]!.renders).toEqual([1, 2, 3]);
	});
});

describe('PreviewVM change feed', () => {
	const change = (kind: string, fileId: string | null): Change => ({ kind, fileId, at: '2026-12-05T10:00:00Z', fields: {} });

	it('reloads the content on a new version of the file, and on a resync', async () => {
		const { vm, add, content } = setup();
		const file = add('notes.txt', 'v1', 'text/plain');
		await vm.open(file.id);
		content.set(file.id, 'v2');

		vm.onChanges({ resync: false, changes: [change('version.created', 'other')] });
		vm.onChanges({ resync: false, changes: [change('version.created', file.id)] });
		await waitUntil(() => vm.content?.kind === 'text' && vm.content.text === 'v2');
		vm.onChanges({ resync: true, changes: [] });
		await waitUntil(() => content.reads.length === 3);

		expect(content.reads).toEqual([file.id, file.id, file.id]);
	});

	it('refreshes only the details on a rename, keeping the content and the page', async () => {
		const { vm, add, files, content, loadPdf } = setup();
		const file = add('report.pdf', '%PDF-1.7', 'application/pdf');
		await vm.open(file.id);
		vm.nextPage();
		files.files.set(file.id, { ...file, name: 'final.pdf' });

		vm.onChanges({ resync: false, changes: [change('file.renamed', file.id)] });

		await waitUntil(() => vm.file?.name === 'final.pdf');
		expect(content.reads).toEqual([file.id]);
		expect(vm.content).toEqual({ kind: 'pdf', document: loadPdf.opened[0] });
		expect(vm.page).toBe(2);
		expect(loadPdf.opened[0]!.destroyed).toBe(false);
	});

	it('shows not found once the file is deleted', async () => {
		const { vm, add, files, urls } = setup();
		const file = add('a.png', 'png', 'image/png');
		await vm.open(file.id);
		files.files.delete(file.id);

		vm.onChanges({ resync: false, changes: [change('file.deleted', file.id)] });

		await waitUntil(() => vm.notFound);
		expect(vm.content).toBeNull();
		expect(urls.live.size).toBe(0);
	});

	it.each(['metadata.updated', 'comment.created', 'annotation.created', 'file.starred', 'permission.added', 'version.updated'])(
		'leaves the preview alone on %s',
		async (kind) => {
			const { vm, add, files, content } = setup();
			const file = add('notes.txt', 'v1', 'text/plain');
			await vm.open(file.id);
			const shown = vm.content;
			const getFile = files.getFile.bind(files);
			let gets = 0;
			files.getFile = (id) => {
				gets++;
				return getFile(id);
			};

			vm.onChanges({ resync: false, changes: [change(kind, file.id)] });
			await new Promise((resolve) => setTimeout(resolve, 0));

			expect([content.reads, gets]).toEqual([[file.id], 0]);
			expect(vm.content).toBe(shown);
		}
	);
});

async function waitUntil(condition: () => boolean): Promise<void> {
	for (let i = 0; i < 50 && !condition(); i++) await new Promise((resolve) => setTimeout(resolve, 0));
	expect(condition()).toBe(true);
}

describe('PreviewVM thumbnail', () => {
	/** A photo with a thumbnail whose content read waits for `release`. */
	function photo(size = 2048) {
		const files = new FakeDriveApi();
		const drive = files.addDrive('D');
		const added = files.addFile(drive.rootId, 'beach.jpg', size);
		const file: DriveFile = { ...added, mimeType: 'image/jpeg', hasThumbnail: true };
		files.files.set(file.id, file);
		let release: () => void = () => undefined;
		const held = new Promise<void>((resolve) => (release = resolve));
		const content = new FakeFileContent();
		content.set(file.id, 'full jpeg');
		const slow = {
			read: async (fileId: string, options: { limit: number; signal?: AbortSignal }) => {
				await held;
				return content.read(fileId, options);
			}
		};
		const thumbnails = new FakeThumbnailService();
		thumbnails.ready(file.id);
		const urls = new FakeObjectUrls();
		const vm = new PreviewVM({
			files,
			content: slow,
			downloader: { download: async () => undefined },
			objectUrls: urls,
			loadPdf: fakePdfLoader(1),
			thumbnails,
			timers: new FakeTimers()
		});
		return { vm, file, urls, thumbnails, release };
	}

	const answered = () => new Promise((resolve) => setTimeout(resolve, 0));

	it('shows the thumbnail while the original loads, then the original', async () => {
		const { vm, file, release } = photo();
		const opening = vm.open(file.id);
		await answered();

		expect(vm.loading).toBe(true);
		expect(vm.content).toBeNull();
		expect(vm.thumbnail).toMatch(/^blob:/);

		release();
		await opening;
		expect(vm.content?.kind).toBe('image');
	});

	it('keeps the thumbnail when the original is over the preview limit', async () => {
		const { vm, file, release } = photo(PREVIEW_LIMITS.image + 1);
		release();
		await vm.open(file.id);
		await answered();

		expect(vm.content).toEqual({ kind: 'none', reason: 'tooLarge' });
		expect(vm.thumbnail).toMatch(/^blob:/);
	});

	it('releases the thumbnail on close, and after one that did not decode', async () => {
		const { vm, file, urls, release } = photo();
		release();
		await vm.open(file.id);
		await answered();
		const thumbnail = vm.thumbnail!;
		vm.dropThumbnail();
		expect(urls.revoked).toContain(thumbnail);
		expect(vm.thumbnail).toBeUndefined();

		vm.close();
		expect(urls.live.size).toBe(0);
	});

	it('shows none without a thumbnail service, and asks again for a reopened file', async () => {
		const { vm, add } = setup();
		await vm.open(add('photo.png', 'png', 'image/png').id);
		expect(vm.thumbnail).toBeUndefined();

		const { vm: other, file, thumbnails, release } = photo();
		release();
		await other.open(file.id);
		expect(thumbnails.calls).toEqual([file.id]);
		other.close();
		await other.open(file.id);
		expect(thumbnails.calls).toEqual([file.id, file.id]);
	});
});
