/** @vitest-environment jsdom */
import { fireEvent, render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeAnnotationsApi } from '$lib/models/annotations/FakeAnnotationsApi';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeFileContent, FakeObjectUrls, fakePdfLoader } from '$lib/models/preview/FakePreview';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { toolFor } from '$lib/viewmodels/annotations/anchors';
import { AnnotationLayerVM } from '$lib/viewmodels/annotations/AnnotationLayerVM.svelte';
import { PreviewVM } from '$lib/viewmodels/preview/PreviewVM.svelte';
import PreviewView from '../preview/PreviewView.svelte';
import AnnotationList from './AnnotationList.svelte';
import { rangeOf, selectionOffsets } from './textOffsets';

async function openAnnotated(name: string, body: string, mimeType: string) {
	const files = new FakeDriveApi();
	const drive = files.addDrive('D');
	const added = files.addFile(drive.rootId, name, body.length);
	files.files.set(added.id, { ...added, mimeType });
	const content = new FakeFileContent();
	content.set(added.id, body);
	const vm = new PreviewVM({
		files,
		content,
		downloader: { download: async () => undefined },
		objectUrls: new FakeObjectUrls(),
		loadPdf: fakePdfLoader(2),
		timers: new FakeTimers()
	});
	const annotations = new FakeAnnotationsApi();
	annotations.addFile(added.id, 'comment', 'v1');
	const layer = new AnnotationLayerVM({ annotations, me: 'ada', timers: new FakeTimers() });
	await Promise.all([vm.open(added.id), layer.open(added.id)]);
	return { vm, layer, annotations, fileId: added.id, driveId: drive.id };
}

/** Pretends the drawing surface is laid out at 800 x 400 pixels from the page origin. */
function layOut(element: Element): void {
	element.getBoundingClientRect = () => ({ left: 0, top: 0, width: 800, height: 400, right: 800, bottom: 400, x: 0, y: 0, toJSON: () => ({}) });
}

describe('annotation views', () => {
	it('draws a box dragged on an image in percent and saves it normalized', async () => {
		const { vm, layer, annotations, driveId } = await openAnnotated('photo.png', 'png', 'image/png');
		render(PreviewView, { vm, driveId, layer });
		render(AnnotationList, { layer, tool: toolFor(vm.content?.kind) });

		const surface = screen.getByRole('application', { name: 'Drag to draw a box and annotate it' });
		layOut(surface);
		await fireEvent.pointerDown(surface, { button: 0, clientX: 80, clientY: 100, pointerId: 1 });
		await fireEvent.pointerMove(surface, { clientX: 400, clientY: 300, pointerId: 1 });
		await fireEvent.pointerUp(surface, { pointerId: 1 });

		expect(screen.getByText('Drag a box on the preview to annotate it.')).toBeInTheDocument();
		await userEvent.type(screen.getByPlaceholderText('Add a note'), 'Crop here');
		await userEvent.click(screen.getByRole('button', { name: 'Save' }));

		expect([...annotations.annotations.values()][0]!.anchor).toEqual({ type: 'bbox', page: 1, x: 0.1, y: 0.25, w: 0.4, h: 0.5 });
		const box = screen.getByRole('button', { name: 'Crop here' });
		expect(box.style.left).toBe('10%');
		expect(box.style.top).toBe('25%');
		expect(box.style.width).toBe('40%');
		expect(box.style.height).toBe('50%');
	});

	it('marks annotations made on an older version in the list and on the preview', async () => {
		const { vm, layer, annotations, fileId, driveId } = await openAnnotated('photo.png', 'png', 'image/png');
		await annotations.createAnnotation(fileId, { type: 'bbox', page: 1, x: 0, y: 0, w: 0.5, h: 0.5 }, { text: 'Old note' });
		annotations.newVersion(fileId, 'v2');
		await annotations.createAnnotation(fileId, { type: 'bbox', page: 1, x: 0.5, y: 0.5, w: 0.5, h: 0.5 }, { text: 'New note' });
		await layer.open(fileId);
		render(PreviewView, { vm, driveId, layer });
		render(AnnotationList, { layer, tool: 'box' });

		expect(screen.getAllByTestId('older-version')).toHaveLength(1);
		expect(screen.getByRole('button', { name: 'Old note (older version)' })).toHaveClass('older');
		expect(screen.getByRole('button', { name: 'New note' })).not.toHaveClass('older');
	});

	it('turns a text selection into a text range draft', async () => {
		const { vm, layer, driveId } = await openAnnotated('notes.txt', 'Hello annotated world', 'text/plain');
		render(PreviewView, { vm, driveId, layer });

		const text = screen.getByTestId('preview-text');
		const selection = document.getSelection()!;
		selection.removeAllRanges();
		selection.addRange(rangeOf(text, 6, 15)!);
		document.dispatchEvent(new Event('selectionchange'));

		expect(layer.draft).toEqual({ type: 'text_range', start: 6, end: 15 });
	});

	it('offers a start and an end mark under audio', async () => {
		const { vm, layer, driveId } = await openAnnotated('talk.mp3', 'mp3', 'audio/mpeg');
		render(PreviewView, { vm, driveId, layer });

		await userEvent.click(screen.getByRole('button', { name: 'Mark start' }));
		expect(layer.draft).toEqual({ type: 'time_range', startMs: 0, endMs: 0 });
		expect(screen.getByRole('button', { name: 'Mark end' })).toBeInTheDocument();
	});
});

describe('textOffsets', () => {
	it('maps offsets across elements both ways', () => {
		const container = document.createElement('div');
		container.innerHTML = '<p>Hello <em>big</em> world</p><p>again</p>';

		const range = rangeOf(container, 4, 13)!;
		expect(range.toString()).toBe('o big wor');
		expect(selectionOffsets(container, range)).toEqual({ start: 4, end: 13 });
		expect(rangeOf(container, 15, 99)!.toString()).toBe('again');
	});

	it('counts code points, so an emoji before the selection is one character', () => {
		const container = document.createElement('div');
		container.innerHTML = '<p>🎉 party <em>🐙 time</em></p>';

		// Code points: 🎉=0, ' '=1, p=2 ... ' '=7, 🐙=8, ' '=9, t=10.
		const range = rangeOf(container, 2, 9)!;
		expect(range.toString()).toBe('party 🐙');
		expect(selectionOffsets(container, range)).toEqual({ start: 2, end: 9 });

		const dom = document.createRange();
		dom.setStart(container.querySelector('em')!.firstChild!, 3);
		dom.setEnd(container.querySelector('em')!.firstChild!, 7);
		expect(dom.toString()).toBe('time');
		expect(selectionOffsets(container, dom)).toEqual({ start: 10, end: 14 });
		expect(rangeOf(container, 10, 14)!.toString()).toBe('time');
	});

	it('ignores empty selections and selections that leave the container', () => {
		const container = document.createElement('div');
		container.textContent = 'inside';
		const outside = document.createElement('div');
		outside.textContent = 'outside';
		const range = document.createRange();
		range.setStart(container.firstChild!, 1);
		expect(selectionOffsets(container, range)).toBeNull();
		range.setEnd(outside.firstChild!, 2);
		expect(selectionOffsets(container, range)).toBeNull();
	});
});
