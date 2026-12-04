import adapter from '@sveltejs/adapter-static';
import { vitePreprocess } from '@sveltejs/vite-plugin-svelte';

/** @type {import('@sveltejs/kit').Config} */
const config = {
	preprocess: vitePreprocess(),
	compilerOptions: {
		runes: true
	},
	kit: {
		// Single-page app: every route falls back to index.html, served by deploy/web/Caddyfile.
		adapter: adapter({ fallback: 'index.html', strict: true }),
		// The fallback page is served at any depth, so asset URLs must be absolute.
		paths: { relative: false }
	}
};

export default config;
