import { sveltekit } from '@sveltejs/kit/vite';
import { svelteTesting } from '@testing-library/svelte/vite';
import type { Plugin } from 'vite';
import { defineConfig } from 'vitest/config';

/**
 * Serves `/config.json` for `vite dev` and `vite preview` from the same environment variables
 * that deploy/web/Caddyfile reads, so `set -a; . ../deploy/.env.local; set +a` is enough.
 */
function runtimeConfig(): Plugin {
	const body = () =>
		JSON.stringify({
			issuer: process.env.RUSTDRIVE_IDENTITY__ISSUER ?? 'http://127.0.0.1:28000',
			clientId: process.env.RUSTDRIVE_PYLOROS_WEB_CLIENT_ID ?? '',
			apiBaseUrl: process.env.RUSTDRIVE_API_URL ?? 'http://127.0.0.1:8080',
			s3Url: process.env.RUSTDRIVE_S3_PUBLIC_URL ?? '',
			davUrl: process.env.RUSTDRIVE_DAV_PUBLIC_URL ?? ''
		});
	const serve = (server: { middlewares: { use: (path: string, fn: Handler) => void } }) => {
		server.middlewares.use('/config.json', (_req, res) => {
			res.setHeader('Content-Type', 'application/json');
			res.end(body());
		});
	};
	return { name: 'rustdrive-runtime-config', configureServer: serve, configurePreviewServer: serve };
}

type Handler = (
	req: unknown,
	res: { setHeader(name: string, value: string): void; end(body: string): void }
) => void;

export default defineConfig({
	plugins: [sveltekit(), svelteTesting(), runtimeConfig()],
	server: { host: '127.0.0.1', port: 5173, strictPort: true },
	test: {
		include: ['src/**/*.test.ts', 'scripts/**/*.test.ts', 'tests/*.test.ts'],
		environment: 'node',
		setupFiles: ['src/vitest-setup.ts'],
		restoreMocks: true
	}
});
