import { defineConfig, devices } from '@playwright/test';
import { WEB_URL } from './tests/stack/env.ts';

/**
 * Drive flows against the running compose stack (`web` profile), a real Pyloros seeded by
 * deploy/pyloros/seed-dev.sh, and `rustdrive serve` on the host. Starts nothing itself; see the
 * stack job in .github/workflows/web.yml and web/README.md for the setup.
 */
export default defineConfig({
	testDir: 'tests/stack',
	fullyParallel: false,
	workers: 1,
	forbidOnly: !!process.env.CI,
	retries: 0,
	timeout: 120_000,
	expect: { timeout: 15_000 },
	reporter: process.env.CI ? [['list'], ['html', { open: 'never', outputFolder: 'playwright-report-stack' }]] : 'list',
	outputDir: 'test-results-stack',
	use: {
		baseURL: WEB_URL,
		trace: 'retain-on-failure'
	},
	projects: [{ name: 'stack', use: { ...devices['Desktop Chrome'] } }]
});
