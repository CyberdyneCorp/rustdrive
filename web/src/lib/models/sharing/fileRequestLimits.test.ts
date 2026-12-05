import { describe, expect, it } from 'vitest';
import type { PublicFileRequest } from '$lib/api/public';
import { checkLimits, mimeAllowed } from './fileRequestLimits';

const request = (limits: Partial<PublicFileRequest> = {}): PublicFileRequest => ({
	title: 'Receipts',
	requireSignIn: false,
	allowedMimeTypes: [],
	...limits
});

const file = (size: number, type = 'application/pdf') => ({ name: 'a.pdf', size, type });
const none = { files: 0, bytes: 0 };

describe('checkLimits', () => {
	it('accepts anything without limits', () => {
		expect(checkLimits(request(), file(10 ** 12, 'application/x-msdownload'), { files: 99, bytes: 10 ** 12 })).toBeNull();
	});

	it('refuses a file over the per-file size, and accepts one exactly at it', () => {
		expect(checkLimits(request({ maxFileBytes: 100 }), file(101), none)).toEqual({ kind: 'too-large', maxFileBytes: 100 });
		expect(checkLimits(request({ maxFileBytes: 100 }), file(100), none)).toBeNull();
	});

	it('counts this session against the file count and the total size', () => {
		expect(checkLimits(request({ maxFiles: 2 }), file(1), { files: 2, bytes: 2 })).toEqual({ kind: 'too-many', maxFiles: 2 });
		expect(checkLimits(request({ maxFiles: 2 }), file(1), { files: 1, bytes: 1 })).toBeNull();
		expect(checkLimits(request({ maxTotalBytes: 10 }), file(4), { files: 1, bytes: 7 })).toEqual({
			kind: 'total-too-large',
			maxTotalBytes: 10
		});
		expect(checkLimits(request({ maxTotalBytes: 10 }), file(3), { files: 1, bytes: 7 })).toBeNull();
	});

	it('refuses a declared type outside the allowed list and leaves an unknown type to the server', () => {
		const pdfOrImages = request({ allowedMimeTypes: ['application/pdf', 'image/*'] });
		expect(checkLimits(pdfOrImages, file(1, 'text/html'), none)).toEqual({
			kind: 'type-not-allowed',
			allowed: ['application/pdf', 'image/*']
		});
		expect(checkLimits(pdfOrImages, file(1, 'image/png'), none)).toBeNull();
		expect(checkLimits(pdfOrImages, file(1, ''), none)).toBeNull();
	});
});

describe('mimeAllowed', () => {
	it('matches wildcards and ignores case and parameters', () => {
		expect(mimeAllowed('Text/Plain; charset=utf-8', ['text/plain'])).toBe(true);
		expect(mimeAllowed('image/svg+xml', ['IMAGE/*'])).toBe(true);
		expect(mimeAllowed('imagery/png', ['image/*'])).toBe(false);
		expect(mimeAllowed('application/pdf', [])).toBe(false);
	});
});
