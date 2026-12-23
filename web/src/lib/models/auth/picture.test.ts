import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { pictureUrl } from './picture';

describe('pictureUrl', () => {
	it('takes a Google account picture', () => {
		const url = 'https://lh3.googleusercontent.com/a/ACg8ocK=s96-c';
		expect(pictureUrl(url)).toBe(url);
	});

	it.each([
		undefined,
		null,
		42,
		'',
		'not a url',
		'http://lh3.googleusercontent.com/a/x',
		'https://lh3.googleusercontent.com.evil.example/a/x',
		'https://lh3.googleusercontent.com@evil.example/a/x',
		'https://user:pass@lh3.googleusercontent.com/a/x',
		'https://evil.example/a/x',
		'javascript:alert(1)',
		'data:image/svg+xml,<svg/>'
	])('refuses %j', (claim) => {
		expect(pictureUrl(claim)).toBeUndefined();
	});

	it('uses the host the content security policy allows', () => {
		const caddyfile = readFileSync(new URL('../../../../../deploy/web/Caddyfile', import.meta.url), 'utf8');
		const allowed = /img-src ([^;]+);/.exec(caddyfile.replace(/^\s*#.*$/gm, ''))?.[1]?.split(' ');
		expect(allowed).toEqual(["'self'", 'data:', 'blob:', 'https://lh3.googleusercontent.com']);
	});
});
