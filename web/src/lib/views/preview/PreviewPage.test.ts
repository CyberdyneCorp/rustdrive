/** @vitest-environment jsdom */
import { render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { FakeInsightsApi, insightsOf, MAKING, NONE } from '$lib/models/ai/FakeInsightsApi';
import { FakeAnnotationsApi } from '$lib/models/annotations/FakeAnnotationsApi';
import { FakeCommentsApi } from '$lib/models/comments/FakeCommentsApi';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeLabelsApi } from '$lib/models/labels/FakeLabelsApi';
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
	const labels = new FakeLabelsApi();
	labels.addFile(file.id);
	const insights = new FakeInsightsApi();
	const followers: Array<(batch: unknown) => void> = [];
	world.services = {
		auth: { user: { subject: 'ada' } },
		drives,
		preview: { content, loadPdf: fakePdfLoader(1) },
		downloads: { download: async () => undefined },
		annotations,
		comments,
		sharing: { listPermissions: async () => ({ items: [] }) },
		api,
		labels,
		insights,
		changes: {
			subscribe: (onBatch: (batch: unknown) => void) => {
				followers.push(onBatch);
				return () => undefined;
			}
		}
	};
	return { asked, fileId: file.id, driveB: driveB.id, drives, insights, publish: (batch: unknown) => followers.forEach((follower) => follower(batch)) };
}

describe('PreviewPage', () => {
	it("offers mentions from the loaded file's drive, not the drive the URL names", async () => {
		const { asked, fileId, driveB } = wire();

		render(PreviewPage, { driveId: 'drive-from-a-stale-link', fileId });

		await waitFor(() => expect(asked).toEqual([`/v1/drives/${driveB}/members`]));
	});
});

describe('AI insights on the preview page', () => {
	afterEach(() => vi.useRealTimers());

	it('stops polling when the page goes, as after signing out', async () => {
		vi.useFakeTimers();
		const { fileId, driveB, insights } = wire();
		insights.answer(fileId, MAKING, MAKING);
		const page = render(PreviewPage, { driveId: driveB, fileId });
		await vi.advanceTimersByTimeAsync(2_500);
		expect(insights.calls).toHaveLength(2);
		page.unmount();
		await vi.advanceTimersByTimeAsync(60_000);
		expect(insights.calls).toHaveLength(2);
	});

	it('reads them again for a new version or a changed canDescribe, not for a rename', async () => {
		const { fileId, driveB, drives, insights, publish } = wire();
		const change = async (kind: string, changes: object) => {
			drives.files.set(fileId, { ...drives.files.get(fileId)!, ...changes });
			publish({ changes: [{ fileId, kind }], resync: false });
			await vi.waitFor(() => expect(drives.calls.filter((c) => c.startsWith('getFile'))).toHaveLength(++reads));
			await new Promise((resolve) => setTimeout(resolve, 0));
		};
		let reads = 1;
		insights.answer(fileId, NONE, insightsOf(fileId), NONE);
		render(PreviewPage, { driveId: driveB, fileId });
		await waitFor(() => expect(insights.calls).toHaveLength(1));
		expect(screen.queryByTestId('insights')).toBeNull();

		await change('file.renamed', { name: 'renamed.txt' });
		expect(insights.calls).toHaveLength(1);
		await change('version.created', { currentVersionId: 'v2' });
		await waitFor(() => expect(screen.getByTestId('insights-summary')).toBeInTheDocument());
		await change('file.moved', { canDescribe: true });
		expect(insights.calls).toHaveLength(3);
		expect(await screen.findByRole('button', { name: 'Describe' })).toBeInTheDocument();
	});
});
