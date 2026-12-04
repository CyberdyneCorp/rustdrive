/**
 * Writes the CSP hashes of the inline scripts in the built HTML to `<build>/csp-script-src.txt`.
 *
 * SvelteKit starts the app with one small inline <script> in index.html. The strict CSP in
 * deploy/web/Caddyfile allows exactly that script by hash (`script-src 'self' <hashes>`), so
 * every other inline script, including an injected one, stays blocked. Run after `vite build`.
 *
 * Usage: node scripts/csp-hashes.ts build
 */
import { createHash } from 'node:crypto';
import { readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

export const OUTPUT_FILE = 'csp-script-src.txt';

const INLINE_SCRIPT = /<script(?![^>]*\bsrc\s*=)[^>]*>([\s\S]*?)<\/script>/gi;

export function inlineScriptHashes(html: string): string[] {
	return [...html.matchAll(INLINE_SCRIPT)].map(
		(match) => `'sha256-${createHash('sha256').update(match[1] ?? '', 'utf8').digest('base64')}'`
	);
}

function htmlFiles(dir: string): string[] {
	return readdirSync(dir, { recursive: true, encoding: 'utf8' })
		.filter((name) => name.endsWith('.html'))
		.map((name) => join(dir, name));
}

function main(buildDir: string): void {
	const hashes = new Set(htmlFiles(buildDir).flatMap((file) => inlineScriptHashes(readFileSync(file, 'utf8'))));
	if (hashes.size === 0) throw new Error(`no inline scripts found under ${buildDir}`);
	// No trailing newline: Caddy pastes the file into the header verbatim.
	writeFileSync(join(buildDir, OUTPUT_FILE), [...hashes].sort().join(' '));
	console.log(`csp-hashes: ${hashes.size} inline script hash(es) -> ${join(buildDir, OUTPUT_FILE)}`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
	const buildDir = process.argv[2];
	if (!buildDir) throw new Error('usage: node scripts/csp-hashes.ts <build dir>');
	main(buildDir);
}
