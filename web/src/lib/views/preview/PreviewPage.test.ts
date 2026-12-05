/** @vitest-environment jsdom */
import { render, waitFor } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import { FakeAnnotationsApi } from '$lib/models/annotations/FakeAnnotationsApi';
import { FakeCommentsApi } from '$lib/models/comments/FakeCommentsApi';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeFileContent, fakePdfLoader } from '$lib/models/preview/FakePreview';
import PreviewPage from './PreviewPage.svelte';

const world = vi.hoisted(() => ({ services: null as unknown }));
vi.mock('$lib/di', () => ({ services: () => world.services }));

/** Wires the page over fakes; `asked` records the API paths the mention readers read. */
function wire() {
	const drives = new FakeDriveApi();
	const driveB = drives.addDrive('B');
	const file = drives.addFile(driveB.rootId, 'notes.txt', 5);
	drives.files.set(file.id, { ...file, mimeType: 'text/plain' });
	const content = new FakeFileContent();
	content.set(file.id, 'hello');
	const annotations = new FakeAnnotationsApi();
	annotations.addFile(file.id, 'comment', 'v1');
	const comments = new FakeCommentsApi();
	comments.addFile(file.id, 'comment');
	const asked: string[] = [];
	const api = async (path: string) => {
		asked.push(path);
		return new Response(JSON.stringify({ members: [] }), { headers: { 'Content-Type': 'application/json' } });
	};
	world.services = {
		auth: { user: { subject: 'ada' } },
		drives,
		preview: { content, loadPdf: fakePdfLoader(1) },
		downloads: { download: async () => undefined },
		annotations,
		comments,
		sharing: { listPermissions: async () => ({ items: [] }) },
		api,
		changes: { subscribe: () => () => undefined }
	};
	return { asked, fileId: file.id, driveB: driveB.id };
}

describe('PreviewPage', () => {
	it("offers mentions from the loaded file's drive, not the drive the URL names", async () => {
		const { asked, fileId, driveB } = wire();

		render(PreviewPage, { driveId: 'drive-from-a-stale-link', fileId });

		await waitFor(() => expect(asked).toEqual([`/v1/drives/${driveB}/members`]));
	});
});
