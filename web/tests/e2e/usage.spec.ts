import { expect, test, type Page, type Route } from '@playwright/test';
import { writeFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { APP_ORIGIN } from './env.ts';

/**
 * Storage quotas in the browser (web-usage spec): the shell's usage bar and warning banner, a
 * refused upload in the queue, and Admin → Usage. Each spec answers the usage endpoints itself
 * (`page.route`), so the fake API's shared state stays as other specs expect.
 *
 * With `WEB_SHOTS_DIR` set, the specs also save the README screenshots there (`web-usage.png`,
 * `web-admin-usage.png`).
 */

const GB = 1024 ** 3;
const SHOTS = process.env.WEB_SHOTS_DIR;

function usage(tenantPercent: number, tenantLevel: number, cap: { used: number; cap: number; level: number } | null = null) {
	return {
		tenant: { usedBytes: tenantPercent * GB, pendingBytes: 0, limitBytes: 100 * GB, level: tenantLevel, plan: 'pro' },
		caller: cap
			? { usedBytes: cap.used * GB, pendingBytes: 0, capBytes: cap.cap * GB, level: cap.level }
			: { usedBytes: 2 * GB, pendingBytes: 0, capBytes: null, level: 0 },
		enforced: true
	};
}

const json = (route: Route, body: unknown, status = 200) =>
	route.fulfill({ status, contentType: status >= 400 ? 'application/problem+json' : 'application/json', body: JSON.stringify(body), headers: { 'access-control-allow-origin': APP_ORIGIN } });

/** Shows a presentable name in the session bar (the fake user's name is an XSS probe). */
async function shoot(page: Page, name: string): Promise<void> {
	if (!SHOTS) return;
	await page.evaluate(() => {
		for (const node of document.querySelectorAll('.session-bar *')) {
			if (node.children.length > 0 || !node.textContent) continue;
			if (node.textContent.length > 20) node.textContent = 'Ada Lovelace';
			else if (node.textContent === '<S') node.textContent = 'AL';
		}
	});
	await page.screenshot({ path: resolve(SHOTS, name) });
}

test.use({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: SHOTS ? 2 : 1 });

test('the bar and a dismissible banner at 85 % of the cap, a permanent banner at 100 % of the organization', async ({ page }) => {
	let figures = usage(62, 0, { used: 8.5, cap: 10, level: 80 });
	await page.route(/\/v1\/usage$/, (route) => json(route, figures));
	await page.goto('/drives/drive-e2e');

	const storage = page.getByRole('region', { name: 'Storage usage' });
	await expect(storage).toContainText('8.5 GB of 10.0 GB');
	await expect(storage).toContainText('62.0 GB of 100.0 GB');
	const banner = page.getByTestId('usage-banner');
	await expect(banner).toContainText('Your storage cap is at 80 % or more: 1.5 GB free.');
	await shoot(page, 'web-usage.png');

	await banner.getByRole('button', { name: 'Dismiss storage warning' }).click();
	await expect(banner).toBeHidden();

	figures = usage(100, 100);
	await page.reload();
	await expect(banner).toContainText("The organization's storage is full. New uploads are refused; deleting files still works.");
	await expect(banner.getByRole('button', { name: 'Dismiss storage warning' })).toHaveCount(0);
});

test('an upload refused for the cap is marked failed with the free space and sent once', async ({ page }, testInfo) => {
	const refusal = { status: 507, code: 'quota_exceeded', title: 'Storage quota exceeded', scope: 'user', limitBytes: 10 * GB, usedBytes: 9.5 * GB, requiredBytes: GB };
	let creations = 0;
	await page.route(/\/v1\/uploads$/, (route) => {
		if (route.request().method() !== 'POST') return route.fallback();
		creations += 1;
		return json(route, refusal, 507);
	});
	const path = testInfo.outputPath('big.bin');
	await writeFile(path, Buffer.alloc(1024, 1));

	await page.goto('/drives/drive-e2e');
	await page.getByLabel('Upload files').setInputFiles(path);

	const entry = page.getByTestId('upload-entry').filter({ hasText: 'big.bin' });
	await expect(entry).toContainText('Failed: storage quota exceeded');
	await expect(entry.getByTestId('upload-quota')).toHaveText('Your storage cap is reached: 512.0 MB free.');
	await page.waitForTimeout(1_500);
	expect(creations).toBe(1);
});

test('Admin → Usage shows the plan and users, and sets a cap', async ({ page }) => {
	const users = [
		{ subject: 'ada@example.com', usedBytes: 41 * GB, pendingBytes: 0, capBytes: 50 * GB, level: 80 },
		{ subject: 'grace@example.com', usedBytes: 12 * GB, pendingBytes: 2 * GB, capBytes: null, level: 0 },
		{ subject: 'linus@example.com', usedBytes: 3 * GB, pendingBytes: 0, capBytes: null, level: 0 }
	];
	const days = Array.from({ length: 30 }, (_, i) => ({
		day: `2026-11-${String(i + 1).padStart(2, '0')}`,
		usedBytes: (40 + i * 1.2) * GB,
		peakBytes: (41 + i * 1.2) * GB,
		pendingBytes: 0,
		versions: 1000 + i * 20,
		plan: 'pro',
		limitBytes: 100 * GB,
		takenAt: '2026-12-01T00:05:00Z'
	}));
	const caps: unknown[] = [];
	await page.route(/\/v1\/usage$/, (route) => json(route, usage(76, 0)));
	await page.route(/\/v1\/me$/, (route) =>
		json(route, { subject: 'e2e-user', tenantId: 't', roles: ['admin'], scopes: [], permissions: ['drive.admin.quotas'], installPermissions: [] })
	);
	await page.route(/\/v1\/admin\/usage$/, (route) =>
		json(route, { ...usage(76, 0), planStatus: 'operator', syncedAt: '2026-12-14T10:00:00Z', reconciledAt: '2026-12-14T09:00:00Z', overrideBytes: null, overrideReason: null })
	);
	await page.route(/\/v1\/admin\/usage\/users\?/, (route) => json(route, { users }));
	await page.route(/\/v1\/admin\/usage\/snapshots\?/, (route) => json(route, { snapshots: days }));
	await page.route(/\/v1\/admin\/usage\/users\/[^/]+\/cap$/, (route) => {
		caps.push(route.request().postDataJSON());
		return json(route, { ...users[1], capBytes: 20 * GB });
	});

	await page.goto('/admin/usage');
	await expect(page.getByRole('region', { name: 'Plan' })).toContainText('Set by the operator');
	await expect(page.getByTestId('usage-user')).toHaveCount(3);
	await shoot(page, 'web-admin-usage.png');

	await page.getByRole('button', { name: 'Set the cap of grace@example.com' }).click();
	await page.getByLabel('Cap of grace@example.com in GB').fill('20');
	await page.getByRole('button', { name: 'Save' }).click();
	await expect(page.getByTestId('usage-user').nth(1).getByTestId('usage-cap')).toHaveText('20.0 GB');
	expect(caps).toEqual([{ capBytes: 20 * GB }]);
});
