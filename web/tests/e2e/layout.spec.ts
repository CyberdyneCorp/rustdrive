import { expect, test } from '@playwright/test';

/** The app shell's sidebar collapses below 768 px (web-app spec, narrow screens). */

test('at 600 px the navigation is hidden until Open navigation is pressed, and Escape hides it again', async ({ page }) => {
	await page.setViewportSize({ width: 600, height: 800 });
	await page.goto('/drives/drive-e2e');

	const nav = page.getByRole('navigation', { name: 'App' });
	const toggle = page.getByRole('button', { name: 'Open navigation' });
	await expect(toggle).toBeVisible();
	await expect(nav).toBeHidden();

	await toggle.click();
	await expect(nav).toBeVisible();
	await expect(nav.getByRole('link', { name: 'My drives' })).toBeFocused();
	// The page behind the drawer is inert while it is open.
	await expect(page.locator('main').locator('..')).toHaveAttribute('inert', '');

	await page.keyboard.press('Escape');
	await expect(nav).toBeHidden();
	await expect(toggle).toBeFocused();
});

test('at 1280 px the navigation is always shown and has no toggle', async ({ page }) => {
	await page.setViewportSize({ width: 1280, height: 800 });
	await page.goto('/drives/drive-e2e');

	await expect(page.getByRole('navigation', { name: 'App' })).toBeVisible();
	await expect(page.getByRole('button', { name: 'Open navigation' })).toBeHidden();
});
