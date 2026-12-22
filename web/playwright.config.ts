import { resolve } from 'node:path';
import { defineConfig, devices } from '@playwright/test';
import { API_URL, APP_ORIGIN, APP_PORT, APP_SERVER, CLIENT_ID, ISSUER } from './tests/e2e/env.ts';

/** The same pinned image deploy/web/README.md documents for serving the app. */
const CADDY_IMAGE = 'caddy:2.11.9-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0';
const CONTAINER = process.env.E2E_CONTAINER ?? 'rustdrive-web-e2e';

const appEnv = {
	RUSTDRIVE_IDENTITY__ISSUER: ISSUER,
	RUSTDRIVE_PYLOROS_WEB_CLIENT_ID: CLIENT_ID,
	RUSTDRIVE_API_URL: API_URL
};

// By default the built app (npm run build) is served by Caddy with deploy/web/Caddyfile, so the
// specs run against the real CSP. Needs Docker. E2E_APP_SERVER=preview serves it with vite preview.
const caddy = [
	`docker rm -f ${CONTAINER} >/dev/null 2>&1;`,
	'docker run --rm',
	`--name ${CONTAINER}`,
	`-p 127.0.0.1:${APP_PORT}:8080`,
	...Object.keys(appEnv).map((name) => `-e ${name}`),
	`-v "${resolve('build')}:/srv:ro"`,
	`-v "${resolve('../deploy/web/Caddyfile')}:/etc/caddy/Caddyfile:ro"`,
	CADDY_IMAGE
].join(' ');
const preview = `npx vite preview --host 127.0.0.1 --port ${APP_PORT} --strictPort`;

export default defineConfig({
	testDir: 'tests/e2e',
	fullyParallel: false,
	forbidOnly: !!process.env.CI,
	retries: 0,
	reporter: process.env.CI ? [['list'], ['html', { open: 'never' }]] : 'list',
	use: {
		baseURL: APP_ORIGIN,
		trace: 'retain-on-failure'
	},
	projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'] } }],
	webServer: [
		{
			command: 'node tests/e2e/fake-issuer.ts',
			url: `${ISSUER}/.well-known/openid-configuration`,
			reuseExistingServer: false
		},
		{
			command: 'node tests/e2e/fake-api.ts',
			url: `${API_URL}/__uploads`,
			reuseExistingServer: false
		},
		{
			command: APP_SERVER === 'caddy' ? caddy : preview,
			env: appEnv,
			url: `${APP_ORIGIN}/config.json`,
			reuseExistingServer: false,
			timeout: 120_000,
			gracefulShutdown: { signal: 'SIGTERM', timeout: 10_000 }
		}
	]
});
