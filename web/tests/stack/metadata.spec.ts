import { readFileSync } from 'node:fs';
import { expect, test, type BrowserContext, type Locator, type Page } from '@playwright/test';
import { createFolder, openDriveRoot, openFolder, row, uploadText } from './drive.ts';
import { devUser, WEB_URL } from './env.ts';
import { bearerOf, getJson, idFromUrl, openPreview, search, sendJson, shareWithUser, uploadFile } from './metadata.ts';
import { accessToken, signIn, subjectOf } from './session.ts';

/**
 * Phase-3 flows against the stack (phase-3 tasks.md 8.4): schema-backed metadata, a PDF
 * annotation, a comment that mentions another user, a label found by search, and a file the
 * second user cannot read missing from their search results. The seeded member does the work in
 * one signed-in page; the seeded guest is the second user, in a context of their own; the seeded
 * admin registers the schema through the API. Three password sign-ins in all, so the suite stays
 * under Pyloros' 10 per minute. Names and the label carry a per-run suffix, so the suite can run
 * again on the same stack; the schema's namespace is fixed and gets a new version per run.
 */
const RUN = Date.now().toString(36);
const NAMESPACE = 'e2e.contract';
const SCHEMA = {
	type: 'object',
	required: ['status'],
	properties: {
		status: { title: 'Status', enum: ['draft', 'signed'] },
		value: { title: 'Value', type: 'integer', minimum: 0 }
	}
};
const PDF = readFileSync(new URL('../e2e/fixtures/preview.pdf', import.meta.url));

test.describe.configure({ mode: 'serial' });

let contexts: BrowserContext[] = [];
/** The member's page and API token. */
let member: Page;
let memberToken = '';
/** The guest's page and identity-provider subject. */
let guest: Page;
let guestSubject = '';

test.beforeAll(async ({ browser }) => {
	const open = async () => {
		const context = await browser.newContext({ baseURL: WEB_URL });
		contexts.push(context);
		return context.newPage();
	};
	[member, guest] = await Promise.all([open(), open()]);
	await signIn(member, devUser('member'));
	memberToken = await bearerOf(member);
	// The guest signs in once, so the tenant knows them and they can be granted and mentioned.
	await signIn(guest, devUser('guest'));
	const [response] = await Promise.all([
		guest.waitForResponse((r) => new URL(r.url()).pathname === '/v1/shared-with-me' && r.ok()),
		guest.goto('/shared-with-me')
	]);
	guestSubject = await subjectOf(response.request());
});

test.afterAll(async () => {
	await Promise.all(contexts.map((context) => context.close()));
	contexts = [];
});

/** Reloads `page` until `target` shows: for grants that reach the graph after the request. */
async function shownAfterReload(page: Page, target: Locator): Promise<void> {
	await expect(async () => {
		await page.reload();
		await expect(target).toBeVisible({ timeout: 2_000 });
	}).toPass({ timeout: 60_000 });
}

test('a member fills in metadata against a schema an admin registered', async () => {
	const FILE = `contract ${RUN}.txt`;
	const panel = member.getByRole('region', { name: 'Metadata' });
	let fileId = '';
	let registeredVersion = 0;

	await test.step('an admin registers the schema through the API', async () => {
		const admin = accessToken(devUser('admin'), { adminScope: true });
		const schema = await sendJson<{ version: number }>(admin, 'POST', '/v1/metadata-schemas', { namespace: NAMESPACE, schema: SCHEMA });
		expect(schema.version).toBeGreaterThan(0);
		registeredVersion = schema.version;
	});

	await test.step('the member opens a file and gets a form for the namespace', async () => {
		await openDriveRoot(member);
		await uploadText(member, FILE, `contract ${RUN}\n`);
		fileId = await openPreview(member, FILE);
		await panel.getByRole('button', { name: NAMESPACE }).click();
		await expect(panel.getByRole('heading', { name: NAMESPACE })).toBeVisible();
	});

	await test.step('a value the schema refuses is marked on its field and cannot be saved', async () => {
		await panel.getByLabel('Status').selectOption('signed');
		await panel.getByLabel('Value').fill('-5');
		await expect(panel.getByLabel('Value')).toHaveAttribute('aria-invalid', 'true');
		await expect(panel.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
	});

	await test.step('a valid document is saved and checked against the schema', async () => {
		await panel.getByLabel('Value').fill('12000');
		await panel.getByRole('button', { name: 'Save', exact: true }).click();
		await expect(panel.getByRole('button', { name: 'Delete' })).toBeVisible();
		const stored = await getJson<{ doc: unknown; schemaVersion?: number }>(memberToken, `/v1/files/${fileId}/metadata/${NAMESPACE}`);
		expect(stored.doc).toEqual({ status: 'signed', value: 12000 });
		expect(stored.schemaVersion).toBe(registeredVersion);
	});

	await test.step('it is there after a reload', async () => {
		await member.reload();
		await panel.getByRole('button', { name: NAMESPACE }).click();
		await expect(panel.getByLabel('Status')).toHaveValue('"signed"');
		await expect(panel.getByLabel('Value')).toHaveValue('12000');
	});
});

test('a member annotates a page of a PDF', async () => {
	const FILE = `brief ${RUN}.pdf`;
	const NOTE = `Check this figure ${RUN}`;
	const annotations = member.getByRole('region', { name: 'Annotations' });

	await test.step('the member opens the PDF on its second page', async () => {
		await openDriveRoot(member);
		await uploadFile(member, FILE, 'application/pdf', PDF);
		await openPreview(member, FILE);
		await expect(member.getByTestId('pdf-page')).toHaveText('Page 1 of 2');
		await member.getByRole('button', { name: 'Next page' }).click();
		await expect(member.getByTestId('pdf-page')).toHaveText('Page 2 of 2');
	});

	await test.step('drags a box over the page and saves a note on it', async () => {
		const surface = member.getByRole('application', { name: 'Drag to draw a box and annotate it' });
		const box = (await surface.boundingBox())!;
		await member.mouse.move(box.x + box.width * 0.2, box.y + box.height * 0.2);
		await member.mouse.down();
		await member.mouse.move(box.x + box.width * 0.6, box.y + box.height * 0.5, { steps: 5 });
		await member.mouse.up();
		await annotations.getByLabel('New annotation: Box on page 2').fill(NOTE);
		await annotations.getByRole('button', { name: 'Save' }).click();
		await expect(annotations.getByRole('listitem').filter({ hasText: NOTE })).toContainText('Box on page 2');
		await expect(member.getByRole('button', { name: NOTE })).toBeVisible();
	});

	await test.step('the box is still on page 2 after a reload, and only there', async () => {
		await member.reload();
		await expect(member.getByTestId('pdf-page')).toHaveText('Page 1 of 2');
		await expect(member.getByRole('button', { name: NOTE })).toHaveCount(0);
		await member.getByRole('button', { name: 'Next page' }).click();
		await expect(member.getByRole('button', { name: NOTE })).toBeVisible();
	});
});

test('a member comments with a mention of a user who can read the file', async () => {
	const FILE = `notes ${RUN}.txt`;
	const TEXT = `Please check the totals ${RUN}`;
	const thread = (page: Page) => page.getByRole('region', { name: 'Comments' }).getByTestId('thread').filter({ hasText: TEXT });
	let preview = '';

	await test.step('the member shares a file with the guest', async () => {
		await openDriveRoot(member);
		await uploadText(member, FILE, `notes ${RUN}\n`);
		const fileId = await openPreview(member, FILE);
		preview = new URL(member.url()).pathname;
		await shareWithUser(memberToken, fileId, guestSubject, 'commenter');
		// The mention suggestions are the file's readers as the page loads them.
		await member.reload();
	});

	await test.step('types @ and the start of the guest’s ID, and picks the suggestion', async () => {
		const comments = member.getByRole('region', { name: 'Comments' });
		await comments.getByLabel('New comment').fill(`${TEXT} @${guestSubject.slice(0, 4)}`);
		await comments.getByRole('list', { name: 'Mention someone who can read this file' }).getByRole('button', { name: `@${guestSubject}` }).click();
		await expect(comments.getByLabel('New comment')).toHaveValue(`${TEXT} @${guestSubject} `);
		await comments.getByRole('button', { name: 'Comment', exact: true }).click();
		await expect(thread(member)).toContainText(`@${guestSubject}`);
		await expect(comments.getByLabel('New comment')).toHaveValue('');
	});

	await test.step('the guest opens the file and reads the comment', async () => {
		await guest.goto(preview);
		await shownAfterReload(guest, thread(guest));
		await expect(thread(guest)).toContainText(`@${guestSubject}`);
	});
});

test('a member labels a file and finds it by the label', async () => {
	const FILE = `invoice ${RUN}.txt`;
	const LABEL = `e2e-${RUN}`;

	await test.step('the member attaches a new label from the preview', async () => {
		await openDriveRoot(member);
		await uploadText(member, FILE, `invoice ${RUN}\n`);
		await openPreview(member, FILE);
		const labels = member.getByTestId('file-labels');
		await labels.getByLabel('Add label').fill(LABEL);
		await labels.getByRole('button', { name: 'Add', exact: true }).click();
		await expect(labels.getByRole('list', { name: 'Labels' })).toContainText(LABEL);
	});

	await test.step('the folder listing shows the label, and a search by it finds the file', async () => {
		await openDriveRoot(member);
		await expect(row(member, FILE).getByRole('list', { name: 'Labels' })).toContainText(LABEL);
		const results = await search(member, `label:${LABEL}`);
		await expect(results.getByRole('row', { name: FILE })).toBeVisible();
	});
});

test('a file the guest cannot read is absent from the guest’s search results', async () => {
	const FOLDER = `Shared ${RUN}`;
	const VISIBLE = `visible ${RUN}.txt`;
	const HIDDEN = `hidden ${RUN}.txt`;
	const QUERY = `name ~ "${RUN}" AND name ~ ".txt"`;

	await test.step('the member keeps one file private and shares a folder holding another', async () => {
		await openDriveRoot(member);
		await uploadText(member, HIDDEN, `hidden ${RUN}\n`);
		await createFolder(member, FOLDER);
		const href = await row(member, FOLDER).getByRole('link', { name: FOLDER }).getAttribute('href');
		await openFolder(member, FOLDER);
		await uploadText(member, VISIBLE, `visible ${RUN}\n`);
		await shareWithUser(memberToken, idFromUrl(href!, 'folders'), guestSubject, 'viewer');
	});

	await test.step('the member’s search finds both', async () => {
		const results = await search(member, QUERY);
		await expect(results.getByRole('row', { name: VISIBLE })).toBeVisible();
		await expect(results.getByRole('row', { name: HIDDEN })).toBeVisible();
	});

	await test.step('the guest’s search finds the shared file and not the private one', async () => {
		await guest.goto('/shared-with-me');
		const item = guest.getByTestId('shared-item').filter({ hasText: FOLDER });
		await shownAfterReload(guest, item);
		await item.getByRole('link', { name: FOLDER }).click();
		await expect(row(guest, VISIBLE)).toBeVisible();
		const results = await search(guest, QUERY);
		await expect(results.getByRole('row', { name: VISIBLE })).toBeVisible();
		await expect(results.getByRole('row', { name: HIDDEN })).toHaveCount(0);
		await expect(results.getByRole('button', { name: 'Load more' })).toHaveCount(0);
	});
});
