import { describe, expect, it } from 'vitest';
import { guardRoute, isAdminPath, isPublicLinkPath, safeReturnTo } from './guard';

const at = (path: string) => new URL(path, 'https://drive.example.com');
const signedOut = { signedIn: false, admin: false };
const member = { signedIn: true, admin: false };
const adminSession = { signedIn: true, admin: true };

describe('guardRoute', () => {
	it('sends a visitor without a session to sign-in, remembering the route', () => {
		expect(guardRoute(at('/drives/d1?view=grid#top'), signedOut)).toEqual({
			kind: 'sign-in',
			returnTo: '/drives/d1?view=grid#top',
			admin: false
		});
	});

	it('lets a signed-in user through', () => {
		expect(guardRoute(at('/drives/d1'), member)).toEqual({ kind: 'allow' });
	});

	it('keeps the callback and signed-out pages public', () => {
		expect(guardRoute(at('/auth/callback?code=x'), signedOut)).toEqual({ kind: 'allow' });
		expect(guardRoute(at('/signed-out'), signedOut)).toEqual({ kind: 'allow' });
	});

	it('keeps share-link and file-request pages public', () => {
		expect(guardRoute(at('/s/abc_-123'), signedOut)).toEqual({ kind: 'allow' });
		expect(guardRoute(at('/r/abc_-123?x=1'), signedOut)).toEqual({ kind: 'allow' });
	});
});

describe('guardRoute and the admin scope', () => {
	it('asks for an admin-scoped session on admin routes', () => {
		expect(guardRoute(at('/admin/hooks'), signedOut)).toEqual({
			kind: 'sign-in',
			returnTo: '/admin/hooks',
			admin: true
		});
		expect(guardRoute(at('/admin/hooks?x=1'), member)).toEqual({
			kind: 'sign-in',
			returnTo: '/admin/hooks?x=1',
			admin: true
		});
		expect(guardRoute(at('/admin/hooks'), adminSession)).toEqual({ kind: 'allow' });
	});

	it('drops the admin scope again outside the admin routes', () => {
		expect(guardRoute(at('/settings/webhooks'), adminSession)).toEqual({
			kind: 'sign-in',
			returnTo: '/settings/webhooks',
			admin: false
		});
	});

	it('keeps public routes public whatever the session holds', () => {
		expect(guardRoute(at('/s/abc'), adminSession)).toEqual({ kind: 'allow' });
		expect(guardRoute(at('/auth/callback'), adminSession)).toEqual({ kind: 'allow' });
	});
});

describe('isAdminPath', () => {
	it.each([
		['/admin', true],
		['/admin/', true],
		['/admin/hooks', true],
		['/administrator', false],
		['/settings/admin', false],
		['/', false]
	])('%s -> %s', (path, expected) => {
		expect(isAdminPath(path)).toBe(expected);
	});
});

describe('isPublicLinkPath', () => {
	it.each([
		['/s/token', true],
		['/r/token', true],
		['/s/token/', true],
		['/s/', false],
		['/s', false],
		['/s/token/folders/f1', true],
		['/s//x', false],
		['/drives/d1', false],
		['/x/s/token', false]
	])('%s -> %s', (path, expected) => {
		expect(isPublicLinkPath(path)).toBe(expected);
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
