import { expect, test, type Browser, type BrowserContext, type Page } from '@playwright/test';
import axe from 'axe-core';
import { browserStorage } from './browserStorage.ts';
import { contents, openDriveRoot, row, uploadText } from './drive.ts';
import { devUser, WEB_URL } from './env.ts';
import { HOSTILE_SUMMARY } from './hostileSummary.ts';
import { api, bearerToken, openSignedIn, signIn } from './session.ts';

/**
 * AI insights (ai-metadata-pipeline task 4.4) against the fake gateway that serve-rustdrive.sh
 * starts: the admin reads the notice and consents, the member has a file described, accepts one
 * suggested label, and the admin withdraws the consent, which ends the insights and keeps the
 * label. The gateway answers with markup, which must stay text. Ends without a consent, and starts
 * by withdrawing one that a failed run left.
 */
const RUN = Date.now().toString(36);
const LABEL = `invoice-${RUN}`;
const NAME = `letter ${RUN}.txt`;

const opened: BrowserContext[] = [];
test.afterEach(async () => {
	await Promise.all(opened.splice(0).map((context) => context.close()));
});

async function newPage(browser: Browser): Promise<Page> {
	const context = await browser.newContext({ baseURL: WEB_URL });
	opened.push(context);
	return context.newPage();
}

/** The axe rules a rendered page can break, contrast included, inside `selector`. */
async function violations(page: Page, selector: string): Promise<string[]> {
	await page.evaluate(axe.source);
	return page.evaluate(async (scope) => {
		const { axe: loaded } = window as unknown as { axe: typeof axe };
		const results = await loaded.run(scope);
		return results.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
	}, selector);
}

const state = (admin: Page) => admin.getByTestId('ai-state');

async function withdraw(admin: Page): Promise<void> {
	await admin.getByRole('button', { name: 'Withdraw consent' }).click();
	const dialog = admin.getByRole('dialog', { name: 'Withdraw consent' });
	await expect(dialog).toContainText('hidden at once and then deleted');
	await dialog.getByRole('button', { name: 'Withdraw and delete insights' }).click();
	await expect(state(admin)).toHaveText('Withdrawn');
}

test('an admin consents, a member has a file described and accepts a label, the admin withdraws', async ({ browser }) => {
	test.setTimeout(180_000);
	const admin = await newPage(browser);
	const member = await newPage(browser);
	const panel = member.getByTestId('insights');
	const labels = member.getByTestId('file-labels');

	/** Back to the folder and into the file again, without a full page load. */
	const reopenFile = async () => {
		await member.getByRole('link', { name: 'Back' }).click();
		await contents(member).getByRole('link', { name: NAME }).click();
		await expect(member.getByTestId('preview-text')).toBeVisible();
	};

	await test.step('the admin sees the whole notice as text and that the connection is not encrypted', async () => {
		await signIn(admin, devUser('admin'));
		await openSignedIn(admin, '/admin/ai');
		await expect(admin.getByTestId('ai-notice')).toHaveText('A fake gateway on this machine, for tests. <b>Nothing</b> is stored or logged.');
		await expect(admin.getByRole('note', { name: 'Unencrypted connection' })).toBeVisible();
		if ((await state(admin).textContent())?.trim() === 'Allowed') await withdraw(admin);
		expect(await violations(admin, 'main')).toEqual([]);
	});

	await test.step('without a consent the member is offered nothing', async () => {
		await signIn(member, devUser('member'));
		const listing = member.waitForRequest((request) => new URL(request.url()).searchParams.has('parentId'));
		await openDriveRoot(member);
		const token = await bearerToken(await listing);
		await api(token, '/v1/labels', {
			method: 'POST',
			headers: { 'content-type': 'application/json' },
			body: JSON.stringify({ name: LABEL, color: '#2e7d32' })
		});
		await uploadText(member, NAME, `Invoice 12, filed under ${LABEL}.\n`);
		const answered = member.waitForResponse((response) => response.url().endsWith('/insights'));
		await contents(member).getByRole('link', { name: NAME }).click();
		expect((await answered).status()).toBe(404);
		await expect(member.getByTestId('preview-text')).toBeVisible();
		await expect(panel).toHaveCount(0);
	});

	await test.step('the admin consents', async () => {
		await admin.getByRole('button', { name: 'allow AI processing' }).click();
		await expect(state(admin)).toHaveText('Allowed');
	});

	await test.step('the member finds Describe without reloading the page, and the insights arrive as text', async () => {
		await reopenFile();
		const describe = panel.getByRole('button', { name: 'Describe' });
		await expect(describe).toHaveAccessibleDescription(/sends this file's content to your organization's AI provider/);
		expect(await violations(member, '[data-testid="insights"]')).toEqual([]);
		await describe.click();
		await expect(panel.getByTestId('insights-summary')).toHaveText(HOSTILE_SUMMARY, { timeout: 60_000 });
		await expect(panel.getByTestId('insights-announcement')).toHaveText('AI insights are ready.');
		await expect(panel).toContainText('Written by AI. May be wrong.');
		await expect(panel.locator('a, img, script')).toHaveCount(0);
		expect(await member.evaluate(() => '__pwned' in window)).toBe(false);
		expect(await violations(member, '[data-testid="insights"]')).toEqual([]);
	});

	await test.step('nothing of the insights is in browser storage or the URL', async () => {
		expect(await browserStorage(member)).not.toContain('evil.example');
		expect(member.url()).not.toContain('evil.example');
	});

	await test.step('the suggested label is attached only when the member accepts it', async () => {
		await expect(labels).toContainText('No labels');
		await panel.getByRole('button', { name: `Accept label ${LABEL}` }).click();
		await expect(labels.getByRole('list', { name: 'Labels' })).toContainText(LABEL);
		await expect(panel.getByText('Suggested labels')).toHaveCount(0);
	});

	await test.step('the admin sees the use and withdraws', async () => {
		await openSignedIn(admin, '/admin/ai');
		await expect(admin.getByTestId('ai-usage-day').last()).toBeVisible();
		await withdraw(admin);
	});

	await test.step('the insights are gone, and the label stays', async () => {
		await reopenFile();
		await expect(labels.getByRole('list', { name: 'Labels' })).toContainText(LABEL);
		await expect(panel).toHaveCount(0);
		await member.getByRole('link', { name: 'Back' }).click();
		await expect(row(member, NAME)).toContainText(LABEL);
	});
});
