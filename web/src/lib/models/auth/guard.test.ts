import { describe, expect, it } from 'vitest';
import { guardRoute, safeReturnTo } from './guard';

const at = (path: string) => new URL(path, 'https://drive.example.com');

describe('guardRoute', () => {
	it('sends a visitor without a session to sign-in, remembering the route', () => {
		expect(guardRoute(at('/drives/d1?view=grid#top'), false)).toEqual({
			kind: 'sign-in',
			returnTo: '/drives/d1?view=grid#top'
		});
	});

	it('lets a signed-in user through', () => {
		expect(guardRoute(at('/drives/d1'), true)).toEqual({ kind: 'allow' });
	});

	it('keeps the callback and signed-out pages public', () => {
		expect(guardRoute(at('/auth/callback?code=x'), false)).toEqual({ kind: 'allow' });
		expect(guardRoute(at('/signed-out'), false)).toEqual({ kind: 'allow' });
	});
});

describe('safeReturnTo', () => {
	it.each([
		['/files?x=1#y', '/files?x=1#y'],
		['/', '/'],
		['', '/'],
		[null, '/'],
		['files', '/'],
		['//evil.example.com/path', '/'],
		['/\\evil.example.com', '/'],
		['https://evil.example.com/', '/'],
		['/auth/callback?code=old', '/']
	])('%s -> %s', (input, expected) => {
		expect(safeReturnTo(input)).toBe(expected);
	});
});
