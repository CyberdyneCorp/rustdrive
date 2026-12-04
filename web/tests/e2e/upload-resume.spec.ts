import { writeFile } from 'node:fs/promises';
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { API_URL, ISSUER } from './env.ts';

const MiB = 1024 * 1024;
/** The app sends 10 MiB chunks, so this is one full chunk and a 2 MiB last one. */
const FIRST_CHUNK = 10 * MiB;
const SIZE = 12 * MiB;

interface UploadLog {
	uploads: Array<{ id: string; offset: number; length: number }>;
	requests: Array<{ method: string; offset: number | null; token: string }>;
}

async function uploadLog(request: APIRequestContext): Promise<UploadLog> {
	return (await request.get(`${API_URL}/__uploads`)).json();
}

function sessionStorageDump(page: Page): Promise<Array<[string, string]>> {
	return page.evaluate(() => Object.entries(sessionStorage));
}

test('an upload interrupted by a reload resumes from the server offset with a fresh token', async ({
	page,
	request
}, testInfo) => {
	const path = testInfo.outputPath('report.bin');
	await writeFile(path, Buffer.alloc(SIZE, 7));
	// The server stores the first chunk and leaves the second unanswered.
	await request.put(`${API_URL}/__hold`);

	await page.goto('/drives/drive-e2e');
	await page.getByLabel('Upload files').setInputFiles(path);
	await expect
		.poll(async () => (await uploadLog(request)).requests.map((r) => `${r.method} ${r.offset ?? ''}`))
		.toEqual(['POST ', 'PATCH 0', `PATCH ${FIRST_CHUNK}`]);
	expect((await uploadLog(request)).uploads).toMatchObject([{ offset: FIRST_CHUNK, length: SIZE }]);

	// The tab remembers the upload URL, and nothing in session storage is a token.
	const tokens: string[] = await (await request.get(`${ISSUER}/__tokens`)).json();
	const stored = await sessionStorageDump(page);
	expect(stored.some(([key]) => key.startsWith('rustdrive.upload::'))).toBe(true);
	for (const token of tokens) expect(JSON.stringify(stored)).not.toContain(token);

	await page.reload();
	const entry = page.getByTestId('upload-entry');
	await expect(entry).toContainText('Interrupted');

	await request.delete(`${API_URL}/__hold`);
	await page.getByLabel('Upload files').setInputFiles(path);
	await expect(entry).toContainText('Done');
	await expect(page.getByRole('row', { name: /report\.bin/ })).toBeVisible();

	// One upload, continued after a HEAD from the stored offset rather than created again.
	const log = await uploadLog(request);
	expect(log.uploads).toMatchObject([{ offset: SIZE, length: SIZE }]);
	const resumed = log.requests.findIndex((r) => r.method === 'HEAD');
	expect(log.requests.slice(resumed).map((r) => `${r.method} ${r.offset ?? ''}`)).toEqual([
		'HEAD ',
		`PATCH ${FIRST_CHUNK}`
	]);
	// The reload dropped the in-memory token; the resumed requests carry the new sign-in's token.
	const before = log.requests[0]!.token;
	const after = log.requests[resumed]!.token;
	expect(after).not.toBe(before);
	expect(await (await request.get(`${ISSUER}/__tokens`)).json()).toEqual(expect.arrayContaining([before, after]));
	expect(await sessionStorageDump(page)).not.toContainEqual([expect.stringMatching(/^rustdrive\.upload::/), expect.anything()]);
});
