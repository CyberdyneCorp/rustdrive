import { randomUUID } from 'node:crypto';
import { expect, test, type Page, type Response } from '@playwright/test';
import { API_URL, APP_SERVER, ISSUER } from './env.ts';

declare global {
	interface Window {
		__cspViolations?: string[];
	}
}

/**
 * Records CSP violations (directive and blocked URI) and every request to the issuer, from before
 * the app starts.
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
	return { page, issuerRequests };
}

type Watched = Awaited<ReturnType<typeof watch>>;

/**
 * The page was served with the CSP and caused no violation. Only deploy/web/Caddyfile sends the
 * CSP, so under any other app server there is nothing to check.
 *
 * SvelteKit's route announcer (`#svelte-announcer`) has an inline `style` attribute, which
 * violates `style-src-attr` on every route of the app. Its violation event is fired at the
 * document (the element is not connected yet) and the CSP has no `report-sample`, so the event
 * cannot name the element. Instead, `style-src-attr` violations are excused only while the
 * announcer is the one element with a `style` attribute: a page that adds its own fails here.
 */
async function expectCspClean(response: Response | null, { page }: Watched) {
	if (APP_SERVER !== 'caddy') return;
	expect(response?.headers()['content-security-policy']).toContain("default-src 'none'");
	const styled = await page.evaluate(() =>
		[...document.querySelectorAll('[style]')].map((element) => element.id || element.tagName)
	);
	expect(styled).toEqual(['svelte-announcer']);
	const violations = await page.evaluate(() => window.__cspViolations ?? []);
	expect(violations.filter((violation) => !violation.startsWith('style-src-attr '))).toEqual([]);
}

async function publicRequests(page: Page, path: string) {
	const all: Array<{ path: string; authorization: string | null }> = await (
		await page.request.get(`${API_URL}/__public`)
	).json();
	return all.filter((request) => request.path === path);
}

test('a share link opens without sign-in, a session bar or a token', async ({ page }) => {
	const watched = await watch(page);
	const response = await page.goto('/s/open');

	await expect(page.getByRole('heading', { name: 'Shared with you' })).toBeVisible();
	await expect(page.getByTestId('user-name')).toHaveCount(0);
	expect(watched.issuerRequests).toEqual([]);
	await expectCspClean(response, watched);
	const requests = await publicRequests(page, '/v1/s/open');
	expect(requests.length).toBeGreaterThan(0);
	for (const request of requests) expect(request.authorization).toBeNull();
});

test('an expired share link says so and shows nothing else', async ({ page }) => {
	const watched = await watch(page);
	const response = await page.goto('/s/gone');

	await expect(page.getByRole('alert')).toContainText('no longer available');
	await expect(page.getByRole('heading')).toHaveCount(0);
	expect(watched.issuerRequests).toEqual([]);
	await expectCspClean(response, watched);
});

test('an unknown file request is not found, and its token is sent URL-encoded', async ({ page }) => {
	await watch(page);
	const token = `no%20such-${randomUUID()}`;
	await page.goto(`/r/${token}`);

	await expect(page.getByRole('alert')).toContainText('does not exist');
	expect(await publicRequests(page, `/v1/r/${token}`)).toHaveLength(1);
});

test('a rate-limited file request offers a retry after Retry-After', async ({ page }) => {
	const watched = await watch(page);
	const token = `busy-${randomUUID()}`;
	const response = await page.goto(`/r/${token}`);

	await expect(page.getByRole('alert')).toContainText('Too many uploads');
	const retry = page.getByRole('button', { name: 'Try again' });
	await expect(retry).toBeEnabled({ timeout: 5_000 });
	await retry.click();

	await expect(page.getByRole('heading', { name: 'Tax documents' })).toBeVisible();
	expect(watched.issuerRequests).toEqual([]);
	await expectCspClean(response, watched);
});
