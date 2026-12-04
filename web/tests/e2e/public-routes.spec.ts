import { expect, test, type Page } from '@playwright/test';
import { API_URL, ISSUER } from './env.ts';

declare global {
	interface Window {
		__cspViolations?: string[];
	}
}

/**
 * Records CSP violations and every request to the issuer, from before the app starts. The
 * `style-src-attr` violation of SvelteKit's route announcer (an inline `style` attribute) happens
 * on every route of the app, signed in or not, so it is left out here.
 */
async function watch(page: Page) {
	const issuerRequests: string[] = [];
	page.on('request', (request) => {
		if (request.url().startsWith(ISSUER)) issuerRequests.push(request.url());
	});
	await page.addInitScript(() => {
		window.__cspViolations = [];
		document.addEventListener('securitypolicyviolation', (event) =>
			window.__cspViolations?.push(`${event.effectiveDirective} ${event.blockedURI}`)
		);
	});
	return {
		issuerRequests,
		cspViolations: async () =>
			(await page.evaluate(() => window.__cspViolations ?? [])).filter(
				(violation) => !violation.startsWith('style-src-attr ')
			)
	};
}

async function publicRequests(page: Page, path: string) {
	const all: Array<{ path: string; authorization: string | null }> = await (
		await page.request.get(`${API_URL}/__public`)
	).json();
	return all.filter((request) => request.path === path);
}

test('a share link opens without sign-in, a session bar or a token', async ({ page }) => {
	const watched = await watch(page);
	await page.goto('/s/open');

	await expect(page.getByRole('heading', { name: 'Shared with you' })).toBeVisible();
	await expect(page.getByTestId('user-name')).toHaveCount(0);
	expect(watched.issuerRequests).toEqual([]);
	expect(await watched.cspViolations()).toEqual([]);
	const requests = await publicRequests(page, '/v1/s/open');
	expect(requests.length).toBeGreaterThan(0);
	for (const request of requests) expect(request.authorization).toBeNull();
});

test('an expired share link says so and shows nothing else', async ({ page }) => {
	const watched = await watch(page);
	await page.goto('/s/gone');

	await expect(page.getByRole('alert')).toContainText('no longer available');
	await expect(page.getByRole('heading')).toHaveCount(0);
	expect(watched.issuerRequests).toEqual([]);
	expect(await watched.cspViolations()).toEqual([]);
});

test('an unknown file request is not found, and its token is sent URL-encoded', async ({ page }) => {
	await watch(page);
	await page.goto('/r/no%20such');

	await expect(page.getByRole('alert')).toContainText('does not exist');
	expect(await publicRequests(page, '/v1/r/no%20such')).toHaveLength(1);
});

test('a rate-limited file request offers a retry after Retry-After', async ({ page }) => {
	const watched = await watch(page);
	await page.goto('/r/busy');

	await expect(page.getByRole('alert')).toContainText('Too many uploads');
	const retry = page.getByRole('button', { name: 'Try again' });
	await expect(retry).toBeEnabled({ timeout: 5_000 });
	await retry.click();

	await expect(page.getByRole('heading', { name: 'Tax documents' })).toBeVisible();
	expect(watched.issuerRequests).toEqual([]);
	expect(await watched.cspViolations()).toEqual([]);
});
