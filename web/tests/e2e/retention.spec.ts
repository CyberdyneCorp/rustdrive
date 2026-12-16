import { expect, test, type Page, type Route } from '@playwright/test';
import { resolve } from 'node:path';
import { APP_ORIGIN } from './env.ts';

/**
 * Admin → Retention in the browser, and what people without its permissions see of it: a refused
 * delete and the number kept after emptying the trash. Each spec answers the endpoints itself
 * (`page.route`), so the fake API's shared state stays as other specs expect.
 *
 * With `WEB_SHOTS_DIR` set, the first spec also saves `web-admin-retention.png` there.
 */

const SHOTS = process.env.WEB_SHOTS_DIR;
const FOLDER = '0197a000-0000-7000-8000-000000000002';
const FILE = '0197a000-0000-7000-8000-000000000001';

const json = (route: Route, body: unknown, status = 200) =>
	route.fulfill({
		status,
		contentType: status >= 400 ? 'application/problem+json' : 'application/json',
		body: JSON.stringify(body),
		headers: { 'access-control-allow-origin': APP_ORIGIN }
	});

async function grant(page: Page, permissions: string[]): Promise<string[]> {
	const requests: string[] = [];
	page.on('request', (request) => {
		const { pathname } = new URL(request.url());
		if (/^\/v1\/admin\/(retention|legal-holds)/.test(pathname)) requests.push(`${request.method()} ${pathname}`);
	});
	await page.route(/\/v1\/me$/, (route) =>
		json(route, { subject: 'e2e-user', tenantId: 't', roles: ['admin'], scopes: [], permissions, installPermissions: [] })
	);
	return requests;
}

const inherited = { trashDays: null, versionKeepLast: null, versionKeepDays: null };
const revision = (rules: object, effectiveAt: string) => ({ revision: 1, rules, createdAt: '2026-12-01T10:00:00Z', createdBy: 'ada', effectiveAt });
const tenantPolicy = (pending: object | null = null) => ({
	scope: 'tenant',
	inForce: null,
	pending,
	effective: { trashDays: { source: 'installation', value: 30 }, versionKeepLast: null, versionKeepDays: null }
});
const folderPolicy = {
	scope: FOLDER,
	inForce: revision({ ...inherited, versionKeepLast: 10 }, '2026-12-01T10:00:00Z'),
	pending: null,
	effective: { trashDays: { source: 'installation', value: 30 }, versionKeepLast: { source: FOLDER, value: 10 }, versionKeepDays: null }
};
const hold = (release: object | null = null) => ({
	id: 'h1',
	name: 'Case 2026-114',
	reason: 'Supplier dispute',
	placedAt: '2026-12-10T09:00:00Z',
	placedBy: 'grace',
	release,
	targets: 1,
	derivedTargets: 0
});

test.use({ viewport: { width: 1440, height: 900 } });

test('an admin shortens the trash period after a preview, and lifts a hold by typing its name', async ({ page }) => {
	await grant(page, ['drive.admin.retention', 'drive.admin.legal_hold']);
	let pending: object | null = null;
	const puts: unknown[] = [];
	const releases: unknown[] = [];
	const rules = { ...inherited, trashDays: 7 };
	const effectiveAt = '2026-12-19T12:00:00Z';
	await page.route(/\/v1\/admin\/retention\/policies$/, (route) => json(route, { policies: [tenantPolicy(pending), folderPolicy] }));
	await page.route(/\/v1\/admin\/retention\/policies\/preview$/, (route) =>
		json(route, {
			current: tenantPolicy(),
			shortens: true,
			due: { trashedItems: 12, trashedBytes: 3_145_728, versions: 0, versionBytes: 0 },
			effectiveAt,
			confirmationToken: 'ct-1',
			expiresAt: '2026-12-16T12:10:00Z'
		})
	);
	await page.route(/\/v1\/admin\/retention\/policies\/tenant$/, (route) => {
		puts.push(route.request().postDataJSON());
		pending = revision(rules, effectiveAt);
		return json(route, tenantPolicy(pending));
	});
	await page.route(/\/v1\/admin\/legal-holds\?/, (route) => json(route, { holds: [hold()] }));
	await page.route(/\/v1\/admin\/legal-holds\/h1\/release$/, (route) => {
		releases.push(route.request().postDataJSON());
		return json(route, hold({ at: '2026-12-16T12:00:00Z', by: 'ada', reason: 'Settled' }));
	});

	await page.goto('/admin/retention');
	await expect(page.getByRole('link', { name: 'Retention' })).toHaveAttribute('aria-current', 'page');
	await expect(page.getByTestId('policy')).toHaveCount(2);

	await page.getByRole('button', { name: 'Change the policy of Organization' }).click();
	await page.getByRole('combobox', { name: 'Trash period' }).selectOption('set');
	await page.getByLabel('Trash period: days').fill('7');
	await page.getByRole('button', { name: 'Preview change' }).click();
	await expect(page.getByRole('region', { name: 'Preview of the change' })).toContainText('up to 12 trashed items (3.0 MB)');
	await page.getByRole('button', { name: 'Confirm change' }).click();
	await expect(page.getByTestId('policy-pending')).toContainText('Trash period: 7 days');
	expect(puts).toEqual([{ rules, confirmationToken: 'ct-1' }]);
	if (SHOTS) await page.screenshot({ path: resolve(SHOTS, 'web-admin-retention.png'), fullPage: true });

	await page.getByRole('button', { name: 'Lift Case 2026-114' }).click();
	await page.getByLabel('Reason').fill('Settled');
	await expect(page.getByRole('button', { name: 'Lift hold' })).toBeDisabled();
	await page.getByLabel("Type the hold's name to confirm").fill('Case 2026-114');
	await page.getByRole('button', { name: 'Lift hold' }).click();
	await expect(page.getByTestId('hold-notice')).toContainText('Hold “Case 2026-114” lifted.');
	expect(releases).toEqual([{ reason: 'Settled', confirmName: 'Case 2026-114' }]);
});

test('an admin without the permissions sees no link and sends no retention or hold request', async ({ page }) => {
	const requests = await grant(page, ['drive.admin.quotas']);
	await page.goto('/admin/retention');
	await expect(page.getByRole('status', { name: 'Not authorized' })).toBeVisible();
	await expect(page.getByRole('link', { name: 'Retention' })).toHaveCount(0);
	expect(requests).toEqual([]);
});

test('the trash says what the retention rules kept, and nothing about holds', async ({ page }) => {
	const item = { id: FILE, name: 'contract.pdf', kind: 'file', driveId: 'drive-e2e', size: 10, etag: 'e', starred: false, trashed: true, trashedAt: '2026-12-01T10:00:00Z', confidential: false, createdBy: 'ada', createdAt: '2026-12-01T10:00:00Z', modifiedAt: '2026-12-01T10:00:00Z' };
	await page.route(/\/v1\/trash\?/, (route) =>
		route.request().method() === 'DELETE' ? json(route, { deleted: 3, kept: 1 }) : json(route, { files: [item] })
	);
	await page.route(new RegExp(`/v1/files/${FILE}$`), (route) => {
		if (route.request().method() !== 'DELETE') return route.fallback();
		return json(route, { status: 409, code: 'retained', title: 'Conflict', detail: 'not shown' }, 409);
	});
	await page.goto('/drives/drive-e2e/trash');

	await page.getByRole('checkbox').check();
	await page.getByRole('button', { name: 'Delete forever' }).click();
	await expect(page.getByTestId('operation-failures')).toContainText("contract.pdf: This content is kept by your organization's retention rules.");

	await page.getByRole('button', { name: 'Empty trash…' }).click();
	await page.getByRole('button', { name: 'Empty trash', exact: true }).click();
	await expect(page.getByTestId('trash-kept')).toContainText('1 item was not deleted');
	await expect(page.locator('body')).not.toContainText(/legal|hold/i);
});
