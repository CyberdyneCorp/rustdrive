import { expect, test, type Page } from '@playwright/test';
import { ISSUER } from './env.ts';

async function browserStorage(page: Page) {
	return page.evaluate(async () => ({
		local: Object.entries(localStorage),
		session: Object.entries(sessionStorage),
		cookies: document.cookie,
		indexedDb: (await indexedDB.databases()).map((db) => db.name)
	}));
}

test('sign-in returns to the requested route and keeps every token out of web storage', async ({
	page,
	request
}) => {
	await page.goto('/?tab=recent');

	await expect(page.getByTestId('user-name')).toBeVisible();
	await expect(page).toHaveURL(/\/\?tab=recent$/);

	const tokens: string[] = await (await request.get(`${ISSUER}/__tokens`)).json();
	expect(tokens.length).toBeGreaterThanOrEqual(3);
	const storage = await browserStorage(page);
	expect(storage).toMatchObject({ local: [], cookies: '', indexedDb: [] });
	// Only SvelteKit's own scroll and snapshot state; the pending sign-in entry is gone.
	expect(storage.session.map(([key]) => key).sort()).toEqual(['sveltekit:scroll', 'sveltekit:snapshot']);
	const dump = JSON.stringify(storage);
	for (const token of tokens) expect(dump).not.toContain(token);
});

test('sign-out ends the session and lands on the signed-out page', async ({ page }) => {
	await page.goto('/');
	await expect(page.getByTestId('user-name')).toBeVisible();

	await page.getByRole('button', { name: 'Sign out' }).click();

	await expect(page).toHaveURL(/\/signed-out$/);
	await expect(page.getByText('You are signed out.')).toBeVisible();
	await expect(page.getByTestId('user-name')).toHaveCount(0);
});

test('reloading the sign-in callback while its code exchange runs signs in again, without an error', async ({
	page
}) => {
	// The first token request is held, so the reload lands while the callback page is still
	// exchanging its code: the moment a real user's reload used to end on "Sign in again".
	let release = () => {};
	const held = new Promise<void>((resolve) => (release = resolve));
	let tokenRequests = 0;
	await page.route(`${ISSUER}/token`, async (route) => {
		tokenRequests += 1;
		if (tokenRequests === 1) await held;
		await route.continue().catch(() => {}); // the held request's page is gone by then
	});
	const firstExchange = page.waitForRequest((r) => r.url() === `${ISSUER}/token`);
	await page.goto('/?tab=recent', { waitUntil: 'commit' });
	await firstExchange;
	expect(new URL(page.url()).pathname).toBe('/auth/callback');

	await page.reload({ waitUntil: 'commit' });
	release();

	await expect(page.getByTestId('user-name')).toBeVisible();
	await expect(page).toHaveURL(/\/\?tab=recent$/);
	await expect(page.getByRole('alert')).toHaveCount(0);
	expect(tokenRequests).toBe(2); // a new code, never the spent one again
});
