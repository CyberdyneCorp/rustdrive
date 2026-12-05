import { describe, expect, it } from 'vitest';
import { previewType } from './previewType';

const file = (name: string, mimeType?: string | null) => ({ kind: 'file' as const, name, mimeType });

describe('previewType', () => {
	it.each([
		['photo.png', 'image/png', 'image', 'image/png'],
		['scan.JPG', null, 'image', 'image/jpeg'],
		['report.pdf', 'application/pdf', 'pdf', 'application/pdf'],
		['notes.txt', 'text/plain; charset=utf-8', 'text', 'text/plain'],
		['data.json', 'application/octet-stream', 'text', 'application/json'],
		['README.md', 'text/markdown', 'markdown', 'text/markdown'],
		['README.markdown', '', 'markdown', 'text/markdown'],
		['song.mp3', 'audio/mpeg', 'audio', 'audio/mpeg'],
		['clip.webm', null, 'video', 'video/webm'],
		['movie', 'video/mp4', 'video', 'video/mp4']
	])('previews %s (%s) as %s', (name, mime, kind, labelled) => {
		expect(previewType(file(name, mime))).toEqual({ kind, mime: labelled });
	});

	it('trusts a specific stored type over the extension', () => {
		expect(previewType(file('photo.md', 'image/png'))).toEqual({ kind: 'image', mime: 'image/png' });
	});

	it.each([
		['page.html', 'text/html'],
		['page.htm', null],
		['page.html', 'text/plain'],
		['logo.svg', 'image/svg+xml'],
		['logo.png', 'image/svg+xml'],
		['doc.xhtml', 'application/xhtml+xml'],
		['feed.xml', 'text/plain']
	])('never previews active content: %s (%s)', (name, mime) => {
		expect(previewType(file(name, mime))).toBeNull();
	});

	it.each([
		['archive.zip', 'application/zip'],
		['binary', null],
		['x.constructor', null],
		['x.toString', 'constructor']
	])('has no preview for %s (%s)', (name, mime) => {
		expect(previewType(file(name, mime))).toBeNull();
	});

	it('has no preview for folders and shortcuts', () => {
		expect(previewType({ kind: 'folder', name: 'a.png' })).toBeNull();
		expect(previewType({ kind: 'shortcut', name: 'a.png', mimeType: 'image/png' })).toBeNull();
	});
});
