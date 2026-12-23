import { expect, test, type Page } from '@playwright/test';
import { APP_SERVER } from './env.ts';

declare global {
	interface Window {
		__pwned?: number;
		__cspViolations?: string[];
	}
}

/** Records CSP violations (directive and blocked URI) from before the app starts. */
async function recordCspViolations(page: Page): Promise<void> {
	await page.addInitScript(() => {
		window.__cspViolations = [];
		document.addEventListener('securitypolicyviolation', (event) =>
			window.__cspViolations?.push(`${event.effectiveDirective} ${event.blockedURI}`)
		);
	});
}

/**
 * No CSP violation besides `style-src-attr`, which SvelteKit's route announcer causes on every
 * route (see public-routes.spec.ts). Only deploy/web/Caddyfile sends the CSP.
 */
async function expectNoCspViolation(page: Page): Promise<void> {
	if (APP_SERVER !== 'caddy') return;
	const violations = await page.evaluate(() => window.__cspViolations ?? []);
	expect(violations.filter((violation) => !violation.startsWith('style-src-attr '))).toEqual([]);
}

/** Whether the canvas has a strongly blue pixel: the filled box on page one of the fixture. */
function hasBluePixel(page: Page): Promise<boolean> {
	return page.getByTestId('pdf-canvas').evaluate((canvas: HTMLCanvasElement) => {
		const { data } = canvas.getContext('2d')!.getImageData(0, 0, canvas.width, canvas.height);
		for (let i = 0; i < data.length; i += 4) {
			if (data[i]! < 40 && data[i + 1]! < 40 && data[i + 2]! > 200) return true;
		}
		return false;
	});
}

test.beforeEach(async ({ page }) => {
	await recordCspViolations(page);
});

test('the CSP allows previews only blob: media and same-origin workers, and no eval', async ({ request }) => {
	test.skip(APP_SERVER !== 'caddy', 'only deploy/web/Caddyfile sends the CSP');
	const csp = (await request.get('/drives/drive-e2e/files/preview-pdf')).headers()['content-security-policy'] ?? '';

	expect(csp).toContain("img-src 'self' data: blob: https://lh3.googleusercontent.com;");
	expect(csp).toContain('media-src blob:;');
	expect(csp).toContain("worker-src 'self';");
	expect(csp).not.toMatch(/unsafe-eval|wasm-unsafe-eval|unsafe-inline/);
});

test('a PDF is parsed in a pdf.js worker and drawn page by page under the CSP', async ({ page }) => {
	await page.goto('/drives/drive-e2e/files/preview-pdf');

	await expect(page.getByRole('heading', { name: 'quarterly.pdf' })).toBeVisible();
	await expect(page.getByTestId('pdf-page')).toHaveText('Page 1 of 2');
	await expect.poll(() => hasBluePixel(page)).toBe(true);
	expect(page.workers().map((worker) => worker.url())).toEqual([expect.stringMatching(/\/_app\/immutable\/assets\/pdf\.worker\.min\.[\w-]+\.mjs$/)]);

	await page.getByRole('button', { name: 'Next page' }).click();
	await expect(page.getByTestId('pdf-page')).toHaveText('Page 2 of 2');
	await expect.poll(() => hasBluePixel(page)).toBe(false);
	await expectNoCspViolation(page);
});

test('Markdown is rendered, and a script in it neither runs nor becomes an element', async ({ page }) => {
	await page.goto('/drives/drive-e2e/files/preview-md');

	const article = page.getByTestId('preview-markdown');
	await expect(article.getByRole('heading', { name: 'Release notes' })).toBeVisible();
	await expect(article).toContainText('<script>window.__pwned = 1</script>');
	expect(await article.locator('script, img').count()).toBe(0);
	expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
	await expectNoCspViolation(page);
});

test('an image is shown from a blob: URL', async ({ page }) => {
	await page.goto('/drives/drive-e2e/files/preview-png');

	const image = page.getByTestId('preview-image');
	await expect(image).toHaveAttribute('src', /^blob:/);
	await expect.poll(() => image.evaluate((img: HTMLImageElement) => img.naturalWidth)).toBe(8);
	await expectNoCspViolation(page);
});

test('an HTML file is not previewed', async ({ page }) => {
	const contentRequests: string[] = [];
	page.on('request', (request) => {
		if (request.url().endsWith('/content')) contentRequests.push(request.url());
	});
	await page.goto('/drives/drive-e2e/files/preview-html');

	await expect(page.getByTestId('preview-none')).toHaveText('There is no preview for this type of file.');
	await expect(page.getByRole('button', { name: 'Download' })).toBeVisible();
	expect(contentRequests).toEqual([]);
	expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
});
