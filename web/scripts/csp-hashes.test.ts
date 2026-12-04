import { createHash } from 'node:crypto';
import { describe, expect, it } from 'vitest';
import { inlineScriptHashes } from './csp-hashes.ts';

const sha = (text: string) => `'sha256-${createHash('sha256').update(text).digest('base64')}'`;

describe('inlineScriptHashes', () => {
	it('hashes the exact text of inline scripts and skips external ones', () => {
		const boot = '\n\t\t\t\t{ kit.start(app, element); }\n\t\t\t';
		const html = `<script type="module" src="/_app/x.js"></script><div><script>${boot}</script></div>`;

		expect(inlineScriptHashes(html)).toEqual([sha(boot)]);
	});

	it('finds nothing in a page without inline scripts', () => {
		expect(inlineScriptHashes('<html><script src="/a.js"></script></html>')).toEqual([]);
	});
});
