import { expect, test } from '@playwright/test';
import { APP_SERVER, HOSTILE_NAME } from './env.ts';

declare global {
	interface Window {
		__pwned?: number;
		__inline?: number;
	}
}

test('the app is served with a strict CSP that allows no inline script by default', async ({ request }) => {
	test.skip(APP_SERVER !== 'caddy', 'only deploy/web/Caddyfile sends the CSP');
	const response = await request.get('/some/client/route');
	const csp = response.headers()['content-security-policy'] ?? '';

	expect(response.status()).toBe(200);
	expect(csp).toMatch(/script-src 'self' 'sha256-[A-Za-z0-9+/=]+';/);
	expect(csp).not.toContain('unsafe-inline');
	expect(csp).not.toContain('unsafe-eval');
	expect(csp).toContain("default-src 'none'");
	expect(csp).toContain("frame-ancestors 'none'");
});

test('a name containing a script tag renders as text', async ({ page }) => {
	await page.goto('/');

	await expect(page.getByTestId('user-name')).toHaveText(HOSTILE_NAME);
	expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
	expect(await page.locator('header img, header script').count()).toBe(0);
});

test('CSP blocks an injected inline script', async ({ page }) => {
	test.skip(APP_SERVER !== 'caddy', 'only deploy/web/Caddyfile sends the CSP');
	await page.goto('/');
	await expect(page.getByTestId('user-name')).toBeVisible(); // the hashed bootstrap script ran

	const violation = await page.evaluate(
		() =>
			new Promise<string>((resolve) => {
				document.addEventListener('securitypolicyviolation', (event) => resolve(event.effectiveDirective), {
					once: true
				});
				const script = document.createElement('script');
				script.textContent = 'window.__inline = 1';
				document.body.append(script);
			})
	);

	expect(violation).toBe('script-src-elem');
	expect(await page.evaluate(() => window.__inline)).toBeUndefined();
});
