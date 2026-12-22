import { expect, test, type Browser, type BrowserContext, type Page } from '@playwright/test';
import axe from 'axe-core';
import { browserStorage } from './browserStorage.ts';
import { contents, openDriveRoot, row, uploadText } from './drive.ts';
import { devUser, GATEWAY_URL, WEB_URL } from './env.ts';
import { HOSTILE_PICTURE_TEXT, HOSTILE_SUMMARY } from './hostileAnswers.ts';
import { api, bearerToken, openSignedIn, signIn } from './session.ts';

/**
 * AI insights (ai-metadata-pipeline task 4.4) against the fake gateway that serve-rustdrive.sh
 * starts: the admin reads the notice and consents, the member has a file described, accepts one
 * suggested label, and the admin withdraws the consent, which ends the insights and keeps the
 * label. The gateway answers with markup, which must stay text. Then the text in a picture, shown
 * and copied, and a file that waits while the gateway refuses and is described once it answers.
 * Each test ends without a consent, and starts by withdrawing one that a failed run left.
 *
 * The picture needs a server with the decoder module, like thumbnails.spec.ts.
 */
const RUN = Date.now().toString(36);
const LABEL = `invoice-${RUN}`;
const NAME = `letter ${RUN}.txt`;

// Copying the text in a picture writes to the clipboard, which the test then reads back.
const PERMISSIONS = ['clipboard-read', 'clipboard-write'];

const opened: BrowserContext[] = [];
test.afterEach(async () => {
	await outage(false);
	await Promise.all(opened.splice(0).map((context) => context.close()));
});

async function newPage(browser: Browser): Promise<Page> {
	const context = await browser.newContext({ baseURL: WEB_URL, permissions: PERMISSIONS });
	opened.push(context);
	return context.newPage();
}

/** Has the fake gateway refuse every request, or answer again. */
async function outage(on: boolean): Promise<void> {
	const answer = await fetch(`${GATEWAY_URL}/outage`, { method: on ? 'PUT' : 'DELETE' });
	expect(answer.ok).toBe(true);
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

async function consent(admin: Page): Promise<void> {
	await admin.getByRole('button', { name: 'allow AI processing' }).click();
	await expect(state(admin)).toHaveText('Allowed');
}

/** An admin on Admin → AI who has just consented, and a member at the root of their drive. */
async function consented(browser: Browser): Promise<{ admin: Page; member: Page }> {
	const admin = await newPage(browser);
	await signIn(admin, devUser('admin'));
	await openSignedIn(admin, '/admin/ai');
	await expect(state(admin)).toBeVisible();
	if ((await state(admin).textContent())?.trim() === 'Allowed') await withdraw(admin);
	await consent(admin);
	const member = await newPage(browser);
	await signIn(member, devUser('member'));
	await openDriveRoot(member);
	return { admin, member };
}

/** A PNG with `text` on it, drawn in the page. */
async function scan(page: Page, text: string): Promise<Buffer> {
	const dataUrl = await page.evaluate((words) => {
		const canvas = document.createElement('canvas');
		canvas.width = 640;
		canvas.height = 200;
		const context = canvas.getContext('2d')!;
		context.fillStyle = '#ffffff';
		context.fillRect(0, 0, 640, 200);
		context.fillStyle = '#000000';
		context.font = '32px sans-serif';
		context.fillText(words, 20, 100);
		return canvas.toDataURL('image/png');
	}, text);
	return Buffer.from(dataUrl.split(',')[1]!, 'base64');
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
		await consent(admin);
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

test('the text in a picture arrives, shows as text and can be copied', async ({ browser }) => {
	test.setTimeout(180_000);
	const { admin, member } = await consented(browser);
	const panel = member.getByTestId('insights');
	const picture = `scan ${RUN}.png`;

	await test.step('the member has a picture described', async () => {
		await member.getByLabel('Upload files').setInputFiles({ name: picture, mimeType: 'image/png', buffer: await scan(member, `Invoice 12, ${RUN}`) });
		await expect(member.getByTestId('upload-entry').filter({ hasText: picture })).toContainText('Done');
		await contents(member).getByRole('link', { name: picture }).click();
		await panel.getByRole('button', { name: 'Describe' }).click();
		await expect(panel.getByTestId('insights-summary')).toHaveText(HOSTILE_SUMMARY, { timeout: 60_000 });
	});

	await test.step('its text shows as it stands, with no element made from it', async () => {
		await expect(panel.getByRole('region', { name: 'Text in the picture' })).toBeVisible();
		expect(await panel.getByTestId('insights-text').textContent()).toBe(HOSTILE_PICTURE_TEXT);
		await expect(panel.locator('a, img, script')).toHaveCount(0);
		expect(await member.evaluate(() => '__pwned' in window)).toBe(false);
		expect(await violations(member, '[data-testid="insights"]')).toEqual([]);
	});

	await test.step('Copy text copies all of it', async () => {
		await panel.getByRole('button', { name: 'Copy text' }).click();
		await expect(panel.getByText('Copied.')).toBeVisible();
		expect(await member.evaluate(() => navigator.clipboard.readText())).toBe(HOSTILE_PICTURE_TEXT);
	});

	await withdraw(admin);
});

test('a file waits while the gateway refuses, and is described once it answers', async ({ browser }) => {
	// `ai.sweep` queues what waits once a minute, and the panel asks once a minute.
	test.setTimeout(300_000);
	const { admin, member } = await consented(browser);
	const panel = member.getByTestId('insights');
	const waiting = panel.getByText('The AI provider does not answer right now. The file waits');
	const name = `waits ${RUN}.txt`;

	await test.step('the panel says that the file waits, and offers neither Delete nor Describe', async () => {
		await uploadText(member, name, `This one waits, ${RUN}.\n`);
		await contents(member).getByRole('link', { name }).click();
		await outage(true);
		await panel.getByRole('button', { name: 'Describe' }).click();
		await expect(waiting).toBeVisible({ timeout: 60_000 });
		await expect(panel.getByRole('button')).toHaveCount(0);
		expect(await violations(member, '[data-testid="insights"]')).toEqual([]);
	});

	await test.step('so it does for somebody who opens the file again', async () => {
		await member.getByRole('link', { name: 'Back' }).click();
		await contents(member).getByRole('link', { name }).click();
		await expect(waiting).toBeVisible();
		await expect(panel.getByRole('button')).toHaveCount(0);
	});

	await test.step('the gateway answers again, and the insights arrive without anybody acting', async () => {
		await outage(false);
		await expect(panel.getByTestId('insights-summary')).toHaveText(HOSTILE_SUMMARY, { timeout: 180_000 });
		await expect(panel.getByTestId('insights-announcement')).toHaveText('AI insights are ready.');
		await expect(panel.getByRole('button', { name: 'Delete insights' })).toBeVisible();
	});

	await withdraw(admin);
});
